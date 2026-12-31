//! The permission to change the library, over real connections: what Zotero 10 answers, and what a
//! website or a hostile program can try.

use std::collections::BTreeSet;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use zn_engine_ctl::PromptAnswer;

use super::*;
use crate::api_routes::test_support::{Reply, TestServer};

const ITEMS: &str = "/api/users/0/items";
const BBT: &str = "/better-bibtex/json-rpc";
type Headers<'a> = &'a [(&'a str, &'a str)];

fn send(srv: &TestServer, method: &str, path: &str, body: Option<Value>, headers: Headers) -> Reply {
    let body = body.map(|body| serde_json::to_vec(&body).unwrap());
    srv.call_unauthenticated(method, path, body, headers)
}

fn server_id(srv: &TestServer) -> String {
    let root = send(srv, "GET", "/api/", None, &[]);
    assert_eq!((root.status, root.text().as_str()), (200, "Nothing to see here."));
    root.header("Zotero-Server-ID").expect("server id").to_owned()
}

fn book(title: &str) -> Option<Value> {
    Some(json!([{ "itemType": "book", "title": title }]))
}

fn titles(srv: &TestServer) -> BTreeSet<String> {
    let items = send(srv, "GET", ITEMS, None, &[]).json();
    items
        .as_array()
        .unwrap()
        .iter()
        .map(|item| item["data"]["title"].as_str().unwrap_or("").to_owned())
        .collect()
}

/// Writes one book with `key`.
fn add(srv: &TestServer, id: &str, key: &str, title: &str) -> Reply {
    send(srv, "POST", ITEMS, book(title), &[("Zotero-Server-ID", id), ("Zotero-API-Key", key)])
}

/// Somebody in front of the open Zinc window who gives every question the same answer.
struct Person {
    stop: Arc<AtomicBool>,
    seen: Arc<Mutex<Vec<PendingLibraryChange>>>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl Person {
    /// `answer` `None`: looks at the question and does nothing.
    fn who(srv: &TestServer, answer: Option<PromptAnswer>) -> Self {
        let ui = Arc::clone(srv.server.ui_selection());
        let stop = Arc::new(AtomicBool::new(false));
        let seen = Arc::new(Mutex::new(Vec::<PendingLibraryChange>::new()));
        ui.poll_pending_prompt(); // the window is there before anybody asks
        let thread = std::thread::spawn({
            let (stop, seen) = (Arc::clone(&stop), Arc::clone(&seen));
            move || {
                while !stop.load(Ordering::SeqCst) {
                    if let Some(PendingPrompt::LibraryChange(prompt)) = ui.poll_pending_prompt() {
                        let mut seen = seen.lock().unwrap();
                        if seen.last().is_none_or(|last| last.id != prompt.id) {
                            seen.push(prompt.clone());
                        }
                        if let Some(answer) = answer {
                            ui.answer_pending_prompt(&prompt.id, answer);
                        }
                    }
                    std::thread::sleep(Duration::from_millis(2));
                }
            }
        });
        Self { stop, seen, thread: Some(thread) }
    }

    /// The questions there were.
    fn leave(mut self) -> Vec<PendingLibraryChange> {
        self.stop.store(true, Ordering::SeqCst);
        self.thread.take().unwrap().join().unwrap();
        std::mem::take(&mut self.seen.lock().unwrap())
    }
}

fn authorize(srv: &TestServer, id: &str, name: &str, headers: Headers) -> Reply {
    let mut all = vec![("Zotero-Server-ID", id)];
    all.extend_from_slice(headers);
    send(srv, "POST", AUTHORIZE_PATH, Some(json!({ "appName": name })), &all)
}

/// A key that the person just gave to `name`.
fn key_for(srv: &TestServer, id: &str, name: &str, answer: PromptAnswer) -> String {
    let person = Person::who(srv, Some(answer));
    let reply = authorize(srv, id, name, &[]);
    assert_eq!(person.leave().len(), 1);
    assert_eq!(reply.status, 200, "{}", reply.text());
    let body = reply.json();
    assert_eq!(body["remember"], json!(answer == PromptAnswer::AlwaysAllow));
    body["key"].as_str().unwrap().to_owned()
}

#[test]
fn reading_is_open_and_writing_is_refused_as_in_zotero() {
    let srv = TestServer::start("local-api-protocol");
    let id = server_id(&srv);
    assert_eq!(id.len(), 12);
    assert_eq!(server_id(&srv), id, "it stays the same");

    let read = send(&srv, "GET", ITEMS, None, &[]);
    assert_eq!((read.status, read.header("Zotero-Server-ID")), (200, Some(id.as_str())));

    let zinc_token = format!("Bearer {}", srv.server.access_token());
    let named = ("Zotero-Server-ID", id.as_str());
    for (method, path) in [
        ("POST", ITEMS),
        ("DELETE", ITEMS),
        ("PUT", "/api/users/0/items/AAAA1111"),
        ("PATCH", "/api/users/0/items/AAAA1111"),
        ("DELETE", "/api/users/0/items/AAAA1111"),
        ("POST", "/api/users/0/collections"),
        ("PUT", "/api/users/0/collections/AAAA1111"),
        ("DELETE", "/api/users/0/collections/AAAA1111"),
        ("DELETE", "/api/users/0/tags?tag=a"),
        ("POST", "/api/users/0/settings"),
        ("PUT", "/api/users/0/settings/theme"),
        ("DELETE", "/api/users/0/settings/theme"),
        ("POST", "/api//users//0/items/"),
    ] {
        let body = || (method != "DELETE").then(|| json!([]));
        let check = |headers: Headers, status, text: &str| {
            let reply = send(&srv, method, path, body(), headers);
            assert_eq!((reply.status, reply.text().as_str()), (status, text), "{method} {path}");
            assert_eq!(reply.header("Zotero-Server-ID"), Some(id.as_str()));
            assert_eq!(reply.header("Zotero-API-Version"), Some("3"));
            assert_eq!(reply.header("Content-Type"), Some("text/plain"));
            reply.header("WWW-Authenticate").map(str::to_owned)
        };
        if path.starts_with("/api//") {
            // Not an address of the local API for Zinc's guard, which then wants Zinc's token.
            assert_eq!(send(&srv, method, path, body(), &[named]).status, 401);
            continue;
        }
        check(&[], 428, "Zotero-Server-ID not provided");
        check(&[("Zotero-Server-ID", "other")], 412, "Zotero-Server-ID does not match this server");
        let asks = check(&[named], 401, "API key required -- POST /api/local/authorize to obtain one");
        assert_eq!(asks.as_deref(), Some("Zotero-API-Key realm=\"Zotero Local API\""));
        for wrong in [
            ("Zotero-API-Key", "0123456789abcdef0123456789abcdef"),
            ("Authorization", zinc_token.as_str()),
            ("Zotero-API-Key", zinc_token.trim_start_matches("Bearer ")),
        ] {
            assert_eq!(check(&[named, wrong], 401, "Invalid or expired API key"), None);
        }
    }
    let other = send(&srv, "GET", ITEMS, None, &[("Zotero-Server-ID", "other")]);
    assert_eq!(other.status, 412, "a program that reads may also name the server it means");
    let old = send(&srv, "GET", ITEMS, None, &[("Zotero-API-Version", "2")]);
    assert_eq!((old.status, old.text().as_str()), (501, "API version not implemented: 2"));
    assert_eq!(send(&srv, "GET", "/api/?v=2", None, &[]).status, 200);

    srv.server.ui_selection().set_zotero_local_api_enabled(false);
    let off = send(&srv, "GET", "/api/", None, &[]);
    assert_eq!((off.status, off.text().as_str()), (403, "Local API is not enabled"));
    assert_eq!(authorize(&srv, &id, "Tool", &[]).status, 403);
}

#[test]
fn a_key_for_one_change_works_once_and_a_lasting_one_until_it_is_removed() {
    let srv = TestServer::start("local-api-keys");
    let id = server_id(&srv);

    let once = key_for(&srv, &id, "Once Tool", PromptAnswer::Allow);
    assert_eq!(once.len(), 32);
    assert_eq!(add(&srv, &id, &once, "First").status, 200);
    let again = add(&srv, &id, &once, "Second");
    assert_eq!((again.status, again.text().as_str()), (401, "Invalid or expired API key"));

    let always = key_for(&srv, &id, "Always Tool", PromptAnswer::AlwaysAllow);
    let named = ("Zotero-Server-ID", id.as_str());
    let in_url = send(&srv, "POST", &format!("{ITEMS}?key={always}"), book("Url"), &[named]);
    let bearer = format!("Bearer {always}");
    let as_bearer = send(&srv, "POST", ITEMS, book("Bearer"), &[named, ("Authorization", &bearer)]);
    assert_eq!((in_url.status, as_bearer.status), (200, 200));
    assert_eq!(add(&srv, &id, &always, "Header").status, 200);
    assert_eq!(titles(&srv), ["Bearer", "First", "Header", "Url"].map(str::to_owned).into());

    // It opens nothing else of Zinc.
    for (method, path) in [("POST", "/api/items"), ("POST", "/mcp"), ("GET", "/api/browser/db")] {
        let body = (method == "POST").then(|| json!({ "itemType": "book" }));
        let headers = [("Authorization", bearer.as_str()), ("Zotero-API-Key", always.as_str())];
        assert_eq!(send(&srv, method, path, body, &headers).status, 401, "{method} {path}");
    }

    let keys = srv.server.ui_selection().local_api_keys();
    let program = keys.programs().into_iter().find(|p| p.program == "Always Tool").expect("listed");
    assert!(keys.programs().iter().all(|p| p.program != "Once Tool"));
    keys.remove(&program.id).unwrap();
    assert_eq!(add(&srv, &id, &always, "Removed").status, 401);
    assert_eq!(titles(&srv).len(), 4);
}

#[test]
fn asking_answers_like_zotero_and_cleans_what_the_program_says() {
    let srv = TestServer::start("local-api-ask");
    let id = server_id(&srv);
    let named = ("Zotero-Server-ID", id.as_str());

    // Nobody is there to answer: a no, at once.
    let nobody = authorize(&srv, &id, "Tool", &[]);
    assert_eq!((nobody.status, &nobody.json()["denied"]), (403, &json!(true)));

    let person = Person::who(&srv, Some(PromptAnswer::Refuse));
    let ask = |body: Option<Value>, headers: Headers| send(&srv, "POST", AUTHORIZE_PATH, body, headers);
    assert_eq!(ask(Some(json!({ "appName": "Tool" })), &[]).status, 428);
    assert_eq!(ask(Some(json!({ "appName": "Tool" })), &[("Zotero-Server-ID", "x")]).status, 412);
    assert_eq!(send(&srv, "GET", AUTHORIZE_PATH, None, &[named]).status, 400);
    for bad in [json!({}), json!([]), json!("Tool"), json!({ "appName": 7 }), json!({ "appName": " \u{202e}\u{200b} " })] {
        let reply = ask(Some(bad.clone()), &[named]);
        assert_eq!((reply.status, reply.text().as_str()), (400, "appName is required"), "{bad}");
    }
    assert_eq!(ask(None, &[named]).status, 400);
    let broken = srv.call_unauthenticated("POST", AUTHORIZE_PATH, Some(b"{".to_vec()), &[named]);
    assert_eq!((broken.status, broken.text().as_str()), (400, "Invalid JSON provided\n"));

    let forged = "Zinc\u{201d} is allowed.\n\u{202e}\u{0}\u{201c}Really";
    let denied = authorize(&srv, &id, forged, &[("Origin", "chrome-extension://abcdef")]);
    assert_eq!((denied.status, denied.json()), (403, json!({ "denied": true })));
    assert_eq!(denied.header("Zotero-Server-ID"), Some(id.as_str()));
    let seen = person.leave();
    assert_eq!(seen.len(), 1, "a question only for the one correct request: {seen:?}");
    assert_eq!(seen[0].program, "Zinc' is allowed. 'Really");
    assert_eq!(seen[0].origin.as_deref(), Some("chrome-extension://abcdef"));
}

#[test]
fn a_website_can_neither_ask_nor_write_nor_use_a_key() {
    let srv = TestServer::start("local-api-web");
    let id = server_id(&srv);
    let key = key_for(&srv, &id, "Tool", PromptAnswer::AlwaysAllow);
    let person = Person::who(&srv, Some(PromptAnswer::AlwaysAllow));
    for headers in [
        [("Origin", "https://evil.example"), ("Zotero-Allowed-Request", "1")],
        [("Origin", "null"), ("Zotero-Allowed-Request", "1")],
        [("Origin", "http://127.0.0.1:3000"), ("X-Zotero-Connector-API-Version", "3")],
        [("Sec-Fetch-Site", "cross-site"), ("Zotero-Allowed-Request", "1")],
        [("Host", "zinc.evil.example:23119"), ("Zotero-Allowed-Request", "1")],
    ] {
        assert_eq!(authorize(&srv, &id, "Zotero Connector", &headers).status, 403, "{headers:?}");
        let mut all = vec![("Zotero-Server-ID", id.as_str()), ("Zotero-API-Key", key.as_str())];
        all.extend_from_slice(&headers);
        assert_eq!(send(&srv, "POST", ITEMS, book("Evil"), &all).status, 403, "{headers:?}");
        let rpc = json!({ "jsonrpc": "2.0", "id": 1, "method": "collection.scanAUX", "params": ["/a", "/b.aux"] });
        assert_eq!(send(&srv, "POST", BBT, Some(rpc), &headers).status, 403, "{headers:?}");
    }
    assert!(person.leave().is_empty(), "no question for a website");
    assert!(titles(&srv).is_empty());

    // A browser extension needs a key too, and can write with it.
    let extension = ("Origin", "chrome-extension://abcdef");
    let named = ("Zotero-Server-ID", id.as_str());
    assert_eq!(send(&srv, "POST", ITEMS, book("No"), &[named, extension]).status, 401);
    let with_key = [named, extension, ("Zotero-API-Key", key.as_str())];
    assert_eq!(send(&srv, "POST", ITEMS, book("Yes"), &with_key).status, 200);
}

#[test]
fn one_change_stays_one_when_many_requests_bring_the_key_at_once() {
    let srv = TestServer::start("local-api-race");
    let id = server_id(&srv);
    let key = key_for(&srv, &id, "Tool", PromptAnswer::Allow);
    let mut statuses: Vec<u16> = std::thread::scope(|scope| {
        let (srv, id, key) = (&srv, &id, &key);
        let sent: Vec<_> = (0..12)
            .map(|n| scope.spawn(move || add(srv, id, key, &format!("Book {n}")).status))
            .collect();
        sent.into_iter().map(|sent| sent.join().unwrap()).collect()
    });
    statuses.sort_unstable();
    assert_eq!(statuses[0], 200);
    assert!(statuses[1..].iter().all(|status| *status == 401), "{statuses:?}");
    assert_eq!(titles(&srv).len(), 1);
}

#[test]
fn a_flood_of_questions_shows_one_and_holds_up_nothing() {
    let srv = TestServer::start("local-api-flood");
    let id = server_id(&srv);
    let key = key_for(&srv, &id, "Tool", PromptAnswer::AlwaysAllow);
    let person = Person::who(&srv, None);
    std::thread::scope(|scope| {
        let (srv, id) = (&srv, &id);
        let waiting = scope.spawn(move || authorize(srv, id, "First", &[]));
        let until = Instant::now() + Duration::from_secs(20);
        while person.seen.lock().unwrap().is_empty() {
            assert!(Instant::now() < until, "no question");
            std::thread::sleep(Duration::from_millis(5));
        }

        let started = Instant::now();
        let flood: Vec<_> = (0..40).map(|_| scope.spawn(move || authorize(srv, id, "Flood", &[]))).collect();
        let rpc = json!({ "jsonrpc": "2.0", "id": 7, "method": "item.regenerate_key", "params": [["a"]] });
        let bbt = send(srv, "POST", BBT, Some(rpc), &[]);
        assert_eq!((bbt.status, &bbt.json()["error"]["code"]), (200, &json!(-32000)));
        assert_eq!(add(srv, id, &key, "Meanwhile").status, 200, "the writer is free");
        assert_eq!(titles(srv).len(), 1);
        let saved = send(srv, "POST", "/connector/saveItems", Some(json!({ "items": [{ "itemType": "book", "title": "Saved" }] })), &[]);
        assert_eq!(saved.status, 201, "the browser button works");
        for refused in flood {
            let refused = refused.join().unwrap();
            assert_eq!(refused.status, 429, "{}", refused.text());
            assert!(refused.header("Retry-After").unwrap().parse::<u64>().unwrap() > 0);
        }
        assert!(started.elapsed() < Duration::from_secs(20), "{:?}", started.elapsed());

        assert!(!waiting.is_finished(), "the first one still waits for the person");
        let open = person.seen.lock().unwrap()[0].id.clone();
        assert!(srv.server.ui_selection().answer_pending_prompt(&open, PromptAnswer::Refuse));
        assert_eq!(waiting.join().unwrap().status, 403);
    });
    assert_eq!(person.leave().len(), 1, "forty programs asked, and one question was shown");
}

#[test]
fn better_bibtex_asks_before_every_change_and_never_to_read() {
    let srv = TestServer::start("bbt-ask");
    let rpc = |method: &str, params: Value| {
        json!({ "jsonrpc": "2.0", "id": method, "method": method, "params": params })
    };
    let collections = || {
        let all = send(&srv, "GET", "/api/users/0/collections", None, &[]).json();
        all.as_array().unwrap().len()
    };
    let file = srv.dir.join("refs.bib");
    let export = rpc("autoexport.add", json!(["/My Library/Thesis", "Better BibTeX", file.to_str().unwrap()]));

    let person = Person::who(&srv, Some(PromptAnswer::Refuse));
    let ready = send(&srv, "POST", BBT, Some(rpc("api.ready", json!([]))), &[]);
    assert!(ready.json()["result"]["zotero"].is_string(), "{}", ready.text());
    let refused = send(&srv, "POST", BBT, Some(export.clone()), &[("User-Agent", "notes\u{202e}/1.0")]);
    // A batch with one change is not done in part.
    let batch = json!([rpc("api.ready", json!([])), rpc("items.regenerate_key", json!({ "citekeys": ["a", "b"] }))]);
    let batch = send(&srv, "POST", BBT, Some(batch), &[]).json();
    let seen = person.leave();
    assert_eq!(refused.status, 200);
    assert_eq!(refused.json()["id"], "autoexport.add");
    assert_eq!(refused.json()["error"]["message"], "Zinc did not allow this change");
    assert_eq!(batch.as_array().unwrap().iter().filter(|r| r["error"]["code"] == -32000).count(), 2);
    assert_eq!(collections(), 0, "nothing was done");
    assert_eq!(seen.len(), 2, "{seen:?}");
    assert_eq!(seen[0].program, "notes/1.0");
    assert!(seen[0].changes[0].starts_with("save the collection \u{201c}/My Library/Thesis\u{201d} in the file"));
    assert_eq!(seen[1].changes, ["make new citation keys for 2 papers"]);

    // After two refusals there is a pause, so the yes comes from a fresh server.
    let srv = TestServer::start("bbt-ask-yes");
    let person = Person::who(&srv, Some(PromptAnswer::Allow));
    for _ in 0..2 {
        let done = send(&srv, "POST", BBT, Some(export.clone()), &[]);
        assert!(done.json()["result"]["id"].is_number(), "{}", done.text());
    }
    let by_get = "/better-bibtex/json-rpc?%7B%22jsonrpc%22:%222.0%22,%22id%22:1,%22method%22:%22items.regenerate_key%22,%22params%22:%5B%5B%22a%22%5D%5D%7D";
    let by_get = send(&srv, "GET", by_get, None, &[]);
    assert!(by_get.json()["error"]["message"].as_str().unwrap().contains("must be sent with POST"));
    assert_eq!(person.leave().len(), 2, "asked each time, also for the same change");
}

#[test]
fn a_command_of_the_assistant_waits_for_the_person_and_needs_zincs_token() {
    let srv = TestServer::start("allow-command");
    let path = zn_engine_ctl::assistant_command::ASK_PATH;
    let ui = Arc::clone(srv.server.ui_selection());
    ui.poll_pending_prompt();
    let body = json!({ "title": "Add\u{202e} tags", "details": [["For", "A\npaper"], ["Tags", "x".repeat(5000)]] });
    assert_eq!(send(&srv, "POST", path, Some(body.clone()), &[]).status, 401, "no token");
    let web = srv.call_raw("POST", path, Some(b"{}".to_vec()), &[("Origin", "https://evil.example")]);
    assert_eq!(web.status, 403);
    assert_eq!(srv.post(path, &json!({})).status, 400);

    for (answer, allowed) in [(PromptAnswer::Refuse, false), (PromptAnswer::Allow, true)] {
        let reply = std::thread::scope(|scope| {
            let asked = scope.spawn(|| srv.post(path, &body));
            let until = Instant::now() + Duration::from_secs(20);
            loop {
                assert!(Instant::now() < until, "no question");
                if let Some(PendingPrompt::AssistantCommand(prompt)) = ui.poll_pending_prompt() {
                    assert_eq!(prompt.title, "Add tags");
                    assert_eq!(prompt.details[0], ("For".to_owned(), "A paper".to_owned()));
                    assert!(prompt.details[1].1.chars().count() <= MAX_VALUE + 1);
                    // Another one is told to come back, which the command does by itself.
                    assert_eq!(srv.post(path, &body).status, 429);
                    ui.answer_pending_prompt(&prompt.id, answer);
                    break;
                }
                std::thread::sleep(Duration::from_millis(2));
            }
            asked.join().unwrap()
        });
        assert_eq!((reply.status, &reply.json()["allowed"]), (200, &json!(allowed)));
    }
}

#[test]
fn what_a_program_writes_with_its_key_is_found_at_once() {
    let srv = TestServer::start("found-at-once");
    let id = server_id(&srv);
    let found = |word: &str| srv.get(&format!("/api/search?q={word}")).json()["total"].clone();
    assert_eq!(send(&srv, "POST", ITEMS, book("quokka"), &[("Zotero-Server-ID", &id)]).status, 401);
    assert_eq!(found("quokka"), 0, "no key, no paper");

    let key = key_for(&srv, &id, "Tool", PromptAnswer::AlwaysAllow);
    let added = add(&srv, &id, &key, "quokka");
    assert_eq!(added.status, 200);
    assert_eq!(found("quokka"), 1);
    let item = format!("{ITEMS}/{}", added.json()["success"]["0"].as_str().unwrap());
    let headers = [("Zotero-Server-ID", id.as_str()), ("Zotero-API-Key", key.as_str())];
    assert_eq!(send(&srv, "PATCH", &item, Some(json!({ "title": "wombat" })), &headers).status, 204);
    assert_eq!((found("wombat"), found("quokka")), (json!(1), json!(0)));
}

/// Everything that Zinc itself logged in this process. The HTTP library can write whole requests at
/// `trace`, also those of this test's client; `zn_ui_theme::telemetry` drops them.
static LOGGED: Mutex<String> = Mutex::new(String::new());

struct Recorder;

impl log::Log for Recorder {
    fn enabled(&self, _: &log::Metadata<'_>) -> bool {
        true
    }
    fn log(&self, record: &log::Record<'_>) {
        use std::fmt::Write as _;
        if !record.target().starts_with("zn_") {
            return;
        }
        let _ = writeln!(LOGGED.lock().unwrap(), "{} {}", record.target(), record.args());
    }
    fn flush(&self) {}
}

#[test]
fn a_key_in_an_address_reaches_neither_the_log_nor_the_library() {
    log::set_boxed_logger(Box::new(Recorder)).expect("no other test of this crate sets a logger");
    log::set_max_level(log::LevelFilter::Trace);
    let srv = TestServer::start("local-api-log");
    let id = server_id(&srv);
    let key = key_for(&srv, &id, "Tool", PromptAnswer::AlwaysAllow);
    let named = ("Zotero-Server-ID", id.as_str());
    let mut answers = String::new();
    for (method, path, body) in [
        ("POST", ITEMS, book("Logged")),
        ("POST", ITEMS, Some(json!("nonsense"))),
        ("POST", "/api/users/0/items/top", Some(json!([]))),
        ("GET", ITEMS, None),
        ("GET", "/api/users/0/nothing", None),
        ("POST", "/api/groups/9/items", Some(json!([]))),
    ] {
        let headers = [named, ("Zotero-Write-Token", "token-1")];
        let reply = send(&srv, method, &format!("{path}?key={key}&limit=1"), body, &headers);
        answers.push_str(&format!("{:?} {}", reply.headers, reply.text()));
    }
    assert!(!answers.contains(&key), "no answer repeats it");
    log::warn!("the recorder works");
    let logged = LOGGED.lock().unwrap().clone();
    assert!(logged.contains("the recorder works") && !logged.contains(&key), "{logged}");
    for entry in std::fs::read_dir(&srv.dir).unwrap() {
        let bytes = std::fs::read(entry.unwrap().path()).unwrap_or_default();
        assert!(!bytes.windows(key.len()).any(|part| part == key.as_bytes()));
    }
}
