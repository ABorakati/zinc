//! Parity tests for `core/test/connector/reveal.test.ts` against the routes the app serves:
//! `POST /api/ui/reveal` and the extended `GET /api/ui/selection`.

use super::*;
use serde_json::{json, Map, Value};
use zn_db::db::items::{create_item, patch_item_at, CreateItemOptions};

struct Env {
    db: RusqliteBackend,
    ui: Arc<UiSelectionState>,
    events: Arc<Mutex<Vec<ConnectorEvent>>>,
    sessions: Arc<SessionManager>,
    http: UreqHttpBackend,
}

impl Env {
    fn new() -> Self {
        Self {
            db: RusqliteBackend::open_library(":memory:").unwrap(),
            ui: Arc::new(UiSelectionState::new()),
            events: Arc::new(Mutex::new(Vec::new())),
            sessions: Arc::new(SessionManager::new()),
            http: UreqHttpBackend::web(),
        }
    }

    fn call(&self, method: &str, path: &str, body: Option<&[u8]>) -> ApiResponse {
        let req = ApiRequest {
            method: method.to_owned(),
            path: path.to_owned(),
            query: BTreeMap::new(),
            headers: BTreeMap::new(),
            body: body.map(<[u8]>::to_vec),
        };
        let ref_updates = crate::mcp_ref_updates::ServiceReferenceUpdater::public_web(None);
        route_request(
            &self.db,
            None,
            &self.ui,
            &self.sessions,
            &self.events,
            &self.http,
            &ref_updates,
            &req,
            None,
        )
    }

    fn reveal(&self, body: Value) -> ApiResponse {
        self.call(
            "POST",
            "/api/ui/reveal",
            Some(&serde_json::to_vec(&body).unwrap()),
        )
    }

    fn selection(&self) -> Value {
        let res = self.call("GET", "/api/ui/selection", None);
        assert_eq!(res.status, 200);
        body_json(&res)
    }

    fn make(&self, v: Value) -> String {
        let input: Map<String, Value> = serde_json::from_value(v).unwrap();
        let d = create_item(&self.db, &input, None, CreateItemOptions::default()).unwrap();
        d.data["key"].as_str().unwrap().to_owned()
    }
}

fn body_json(res: &ApiResponse) -> Value {
    serde_json::from_slice(&res.body).unwrap()
}

fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis() as i64
}

#[test]
fn the_selection_starts_without_a_reveal() {
    let env = Env::new();
    assert!(env.selection()["reveal"].is_null());
}

#[test]
fn a_reveal_of_an_existing_item_is_published_with_a_rising_seq_and_bumps_rev() {
    let env = Env::new();
    let key = env.make(json!({ "itemType": "journalArticle", "title": "Revealed paper" }));
    let rev0 = env.ui.connector_state().get_rev();

    let r1 = env.reveal(json!({ "key": key }));
    assert_eq!(r1.status, 200);
    let b1 = body_json(&r1);
    assert_eq!(b1["ok"], true);
    assert!(b1["rev"].as_u64().unwrap() > rev0);
    assert_eq!(b1["itemKey"], key.as_str());

    let reveal = env.selection()["reveal"].clone();
    assert_eq!(reveal["key"], key.as_str());
    assert_eq!(reveal["title"], "Revealed paper");
    assert_eq!(reveal["seq"], b1["seq"]);
    assert!((now_ms() - reveal["at"].as_i64().unwrap()).abs() < 5000);

    let b2 = body_json(&env.reveal(json!({ "key": key })));
    assert_eq!(b2["seq"].as_u64().unwrap(), b1["seq"].as_u64().unwrap() + 1);
    // the window is told once per reveal
    assert_eq!(env.events.lock().unwrap().len(), 2);
}

#[test]
fn a_child_resolves_to_its_parent() {
    let env = Env::new();
    let parent = env.make(json!({ "itemType": "journalArticle", "title": "Parent paper" }));
    let child = env.make(json!({ "itemType": "note", "parentItem": parent, "note": "<p>n</p>" }));
    assert_eq!(env.reveal(json!({ "key": child })).status, 200);
    let reveal = env.selection()["reveal"].clone();
    assert_eq!(reveal["key"], parent.as_str());
    assert_eq!(reveal["title"], "Parent paper");
}

#[test]
fn unknown_or_trashed_items_are_404_bad_input_is_400_and_the_wrong_method_is_405() {
    let env = Env::new();
    let unknown = env.reveal(json!({ "key": "ZZZZZZZZ" }));
    assert_eq!(unknown.status, 404);
    assert!(unknown.headers["content-type"].contains("json"));

    let trashed = env.make(json!({ "itemType": "book", "title": "Trashed book" }));
    let mut patch = Map::new();
    patch.insert("deleted".into(), Value::from(1));
    patch_item_at(&env.db, &trashed, &patch, None).unwrap();
    assert_eq!(env.reveal(json!({ "key": trashed })).status, 404);

    // a child of a trashed parent is not revealed either
    let live = env.make(json!({ "itemType": "book", "title": "Soon trashed" }));
    let kid = env.make(json!({ "itemType": "note", "parentItem": live, "note": "<p>n</p>" }));
    patch_item_at(&env.db, &live, &patch, None).unwrap();
    assert_eq!(env.reveal(json!({ "key": kid })).status, 404);

    assert_eq!(env.reveal(json!({ "key": "../x" })).status, 400);
    assert_eq!(env.reveal(json!({})).status, 400);
    assert_eq!(env.call("POST", "/api/ui/reveal", None).status, 400);
    assert_eq!(
        env.call("POST", "/api/ui/reveal", Some(b"not json")).status,
        400
    );
    assert_eq!(env.call("GET", "/api/ui/reveal", None).status, 405);
    // none of the refused requests published a reveal
    assert!(env.selection()["reveal"].is_null());
    assert!(env.events.lock().unwrap().is_empty());
}

#[test]
fn open_true_picks_the_pdf_or_the_asked_attachment_and_without_a_file_it_only_selects() {
    let env = Env::new();
    let parent = env.make(json!({ "itemType": "journalArticle", "title": "Reveal with open" }));
    let html = env.make(json!({
        "itemType": "attachment",
        "parentItem": parent,
        "title": "Snapshot",
        "linkMode": "imported_url",
        "contentType": "text/html"
    }));
    let pdf = env.make(json!({
        "itemType": "attachment",
        "parentItem": parent,
        "title": "Full Text PDF",
        "linkMode": "imported_file",
        "contentType": "application/pdf"
    }));
    let bare = env.make(json!({ "itemType": "book", "title": "No files" }));

    let a = body_json(&env.reveal(json!({ "key": parent, "open": true })));
    assert_eq!(a["opened"], pdf.as_str());
    let reveal = env.selection()["reveal"].clone();
    assert_eq!(reveal["key"], parent.as_str());
    assert_eq!(reveal["open"]["key"], pdf.as_str());
    assert_eq!(reveal["open"]["title"], "Full Text PDF");

    // asking for the snapshot child opens that one, on the parent's row
    env.reveal(json!({ "key": html, "open": true }));
    let reveal = env.selection()["reveal"].clone();
    assert_eq!(reveal["key"], parent.as_str());
    assert_eq!(reveal["open"]["key"], html.as_str());

    // an item without a readable file is only selected
    let c = body_json(&env.reveal(json!({ "key": bare, "open": true })));
    assert!(c["opened"].is_null());
    assert!(env.selection()["reveal"].get("open").is_none());

    // a plain reveal clears a previous open
    env.reveal(json!({ "key": parent, "open": true }));
    assert!(env.selection()["reveal"].get("open").is_some());
    env.reveal(json!({ "key": parent }));
    assert!(env.selection()["reveal"].get("open").is_none());
}

#[test]
fn the_selection_post_works_and_a_bogus_selection_is_refused() {
    let env = Env::new();
    let post = |body: Value| {
        env.call(
            "POST",
            "/api/ui/selection",
            Some(&serde_json::to_vec(&body).unwrap()),
        )
    };
    assert_eq!(post(json!({ "kind": "trash" })).status, 200);
    assert_eq!(env.selection()["selection"]["kind"], "trash");
    assert_eq!(post(json!({ "kind": "bogus" })).status, 400);
    assert_eq!(post(json!({ "kind": "collection" })).status, 400);
    // a refused selection leaves the earlier one in place
    assert_eq!(env.selection()["selection"]["kind"], "trash");
    assert_eq!(
        post(json!({ "kind": "collection", "key": "COLLAAA2" })).status,
        200
    );
    assert_eq!(env.selection()["selection"]["kind"], "collection");
    assert_eq!(env.call("PUT", "/api/ui/selection", None).status, 405);
}

#[test]
fn a_connector_preflight_is_answered_for_the_extension_and_refused_for_web_pages() {
    let env = Env::new();
    let preflight = |origin: Option<&str>| {
        let mut headers = BTreeMap::new();
        if let Some(o) = origin {
            headers.insert("origin".to_owned(), o.to_owned());
        }
        let req = ApiRequest {
            method: "OPTIONS".into(),
            path: "/connector/saveItems".into(),
            query: BTreeMap::new(),
            headers,
            body: None,
        };
        let ref_updates = crate::mcp_ref_updates::ServiceReferenceUpdater::public_web(None);
        route_request(
            &env.db,
            None,
            &env.ui,
            &env.sessions,
            &env.events,
            &env.http,
            &ref_updates,
            &req,
            None,
        )
        .status
    };
    assert_eq!(preflight(None), 200);
    assert_eq!(preflight(Some("chrome-extension://abcdef")), 200);
    assert_eq!(preflight(Some("https://evil.example")), 403);
}
