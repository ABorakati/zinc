//! Parity tests for `core/test/connector/reveal.test.ts` (`POST /api/ui/reveal` and the extended selection GET).

use super::*;
use crate::connector::state::current_epoch_ms;
use serde_json::Map;
use std::collections::BTreeMap;
use zn_db::db::items::{create_item, patch_item_at, CreateItemOptions};
use zn_db::db::rusqlite_backend::RusqliteBackend;

fn req(method: &str, path: &str, body: Option<&[u8]>) -> ApiRequest {
    let mut headers = BTreeMap::new();
    headers.insert("Content-Type".into(), "application/json".into());
    ApiRequest {
        method: method.to_owned(),
        path: path.to_owned(),
        query: BTreeMap::new(),
        headers,
        body: body.map(|b| b.to_vec()),
    }
}

fn make(db: &RusqliteBackend, v: Value) -> String {
    let input: Map<String, Value> = serde_json::from_value(v).unwrap();
    let d = create_item(db, &input, None, CreateItemOptions::default()).unwrap();
    d.data
        .get("key")
        .and_then(Value::as_str)
        .unwrap()
        .to_owned()
}

fn reveal(db: &RusqliteBackend, state: &ConnectorState, body: Value) -> ApiResponse {
    handle_ui_api(
        db,
        state,
        &req(
            "POST",
            "/api/ui/reveal",
            Some(&serde_json::to_vec(&body).unwrap()),
        ),
    )
    .unwrap()
}

fn body_json(res: &ApiResponse) -> Value {
    serde_json::from_slice(&res.body).unwrap()
}

fn current_reveal(db: &RusqliteBackend, state: &ConnectorState) -> Value {
    let res = handle_ui_api(db, state, &req("GET", "/api/ui/selection", None)).unwrap();
    assert_eq!(res.status, 200);
    body_json(&res)["reveal"].clone()
}

#[test]
fn reveal_of_an_existing_item_is_published_with_a_rising_seq_and_bumps_rev() {
    let db = RusqliteBackend::open_library(":memory:").unwrap();
    let state = ConnectorState::new();
    let key = make(
        &db,
        json!({ "itemType": "journalArticle", "title": "Revealed paper" }),
    );
    let rev0 = state.get_rev();

    let r1 = reveal(&db, &state, json!({ "key": key }));
    assert_eq!(r1.status, 200);
    let b1 = body_json(&r1);
    assert_eq!(b1["ok"], true);
    assert!(b1["rev"].as_u64().unwrap() > rev0);

    let rv = current_reveal(&db, &state);
    assert_eq!(rv["key"], key.as_str());
    assert_eq!(rv["title"], "Revealed paper");
    assert_eq!(rv["seq"], b1["seq"]);
    let at = rv["at"].as_i64().unwrap();
    assert!((current_epoch_ms() - at).abs() < 5000);

    let b2 = body_json(&reveal(&db, &state, json!({ "key": key })));
    assert_eq!(b2["seq"].as_u64().unwrap(), b1["seq"].as_u64().unwrap() + 1);
}

#[test]
fn reveal_of_a_child_resolves_to_its_parent() {
    let db = RusqliteBackend::open_library(":memory:").unwrap();
    let state = ConnectorState::new();
    let parent = make(
        &db,
        json!({ "itemType": "journalArticle", "title": "Parent paper" }),
    );
    let child = make(
        &db,
        json!({ "itemType": "note", "parentItem": parent, "note": "<p>child note</p>" }),
    );

    let res = reveal(&db, &state, json!({ "key": child }));
    assert_eq!(res.status, 200);
    let rv = current_reveal(&db, &state);
    assert_eq!(rv["key"], parent.as_str());
    assert_eq!(rv["title"], "Parent paper");
}

#[test]
fn reveal_refuses_unknown_trashed_and_malformed_requests() {
    let db = RusqliteBackend::open_library(":memory:").unwrap();
    let state = ConnectorState::new();

    let unknown = reveal(&db, &state, json!({ "key": "ZZZZZZZZ" }));
    assert_eq!(unknown.status, 404);
    assert!(unknown.headers["content-type"].contains("json"));

    let trashed = make(&db, json!({ "itemType": "book", "title": "Trashed book" }));
    let mut patch = Map::new();
    patch.insert("deleted".into(), Value::from(1));
    patch_item_at(&db, &trashed, &patch, None).unwrap();
    assert_eq!(reveal(&db, &state, json!({ "key": trashed })).status, 404);

    // a child of a trashed parent is not revealed either
    let live = make(&db, json!({ "itemType": "book", "title": "Soon trashed" }));
    let kid = make(
        &db,
        json!({ "itemType": "note", "parentItem": live, "note": "<p>n</p>" }),
    );
    patch_item_at(&db, &live, &patch, None).unwrap();
    assert_eq!(reveal(&db, &state, json!({ "key": kid })).status, 404);

    assert_eq!(reveal(&db, &state, json!({ "key": "../x" })).status, 400);
    assert_eq!(reveal(&db, &state, json!({})).status, 400);
    assert_eq!(
        handle_ui_api(&db, &state, &req("POST", "/api/ui/reveal", None))
            .unwrap()
            .status,
        400
    );
    assert_eq!(
        handle_ui_api(
            &db,
            &state,
            &req("POST", "/api/ui/reveal", Some(b"not json"))
        )
        .unwrap()
        .status,
        400
    );
    assert_eq!(
        handle_ui_api(&db, &state, &req("GET", "/api/ui/reveal", None))
            .unwrap()
            .status,
        405
    );
    // none of the refused requests published a reveal
    assert!(current_reveal(&db, &state).is_null());
}

#[test]
fn open_true_picks_the_pdf_or_the_asked_attachment_and_without_a_file_only_selects() {
    let db = RusqliteBackend::open_library(":memory:").unwrap();
    let state = ConnectorState::new();
    let parent = make(
        &db,
        json!({ "itemType": "journalArticle", "title": "Reveal with open" }),
    );
    let html = make(
        &db,
        json!({
            "itemType": "attachment",
            "parentItem": parent,
            "title": "Snapshot",
            "linkMode": "imported_url",
            "contentType": "text/html"
        }),
    );
    let pdf = make(
        &db,
        json!({
            "itemType": "attachment",
            "parentItem": parent,
            "title": "Full Text PDF",
            "linkMode": "imported_file",
            "contentType": "application/pdf"
        }),
    );
    let bare = make(&db, json!({ "itemType": "book", "title": "No files" }));

    let a = body_json(&reveal(&db, &state, json!({ "key": parent, "open": true })));
    assert_eq!(a["opened"], pdf.as_str());
    let rv = current_reveal(&db, &state);
    assert_eq!(rv["key"], parent.as_str());
    assert_eq!(rv["open"]["key"], pdf.as_str());
    assert_eq!(rv["open"]["title"], "Full Text PDF");

    // asking for the snapshot child opens that one, on the parent's row
    reveal(&db, &state, json!({ "key": html, "open": true }));
    let rv = current_reveal(&db, &state);
    assert_eq!(rv["key"], parent.as_str());
    assert_eq!(rv["open"]["key"], html.as_str());

    // an item without a readable file is only selected
    let c = body_json(&reveal(&db, &state, json!({ "key": bare, "open": true })));
    assert!(c["opened"].is_null());
    assert!(current_reveal(&db, &state).get("open").is_none());

    // a plain reveal clears a previous open
    reveal(&db, &state, json!({ "key": parent, "open": true }));
    assert!(current_reveal(&db, &state).get("open").is_some());
    reveal(&db, &state, json!({ "key": parent }));
    assert!(current_reveal(&db, &state).get("open").is_none());
}
