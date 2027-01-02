//! Parity tests for `getSelectedCollection` in `core/test/connector/connector.test.ts`.

use super::*;
use crate::connector::ui::handle_ui_api;
use serde_json::{json, Map, Value};
use zn_base::types::ApiRequest;
use zn_db::db::collections::{create_collection, CreateCollectionOptions};
use zn_db::db::items::{create_item, CreateItemOptions};
use zn_db::db::libraries::{upsert_group_library, GroupInfo};
use zn_db::db::rusqlite_backend::RusqliteBackend;

fn library_with_tree_and_tags() -> RusqliteBackend {
    let db = RusqliteBackend::open_library(":memory:").unwrap();
    create_collection(
        &db,
        "Root",
        None,
        None,
        CreateCollectionOptions {
            key: Some("COLLAAA1".into()),
        },
    )
    .unwrap();
    create_collection(
        &db,
        "Sub",
        Some("COLLAAA1"),
        None,
        CreateCollectionOptions {
            key: Some("COLLAAA2".into()),
        },
    )
    .unwrap();
    for (title, tags) in [
        ("Liver scan", json!(["imaging", "ml"])),
        ("Other paper", json!(["ml"])),
    ] {
        let input: Map<String, Value> = serde_json::from_value(json!({
            "itemType": "journalArticle",
            "title": title,
            "tags": tags
        }))
        .unwrap();
        create_item(&db, &input, None, CreateItemOptions::default()).unwrap();
    }
    db
}

fn ui_req(method: &str, path: &str, body: Option<Value>) -> ApiRequest {
    let mut headers = BTreeMap::new();
    headers.insert("Content-Type".into(), "application/json".into());
    ApiRequest {
        method: method.to_owned(),
        path: path.to_owned(),
        query: BTreeMap::new(),
        headers,
        body: body.map(|v| serde_json::to_vec(&v).unwrap()),
    }
}

#[test]
fn library_by_default_with_the_collection_tree_flags_and_tags() {
    let db = library_with_tree_and_tags();
    let state = ConnectorState::new();
    let resp = selected_collection_response(&db, &state).unwrap();
    let j = serde_json::to_value(&resp).unwrap();

    assert_eq!(j["libraryID"], 1);
    assert_eq!(j["libraryName"], "My Library");
    assert_eq!(j["libraryEditable"], true);
    assert_eq!(j["filesEditable"], true);
    assert_eq!(j["editable"], true);
    assert_eq!(j["id"], Value::Null);
    assert_eq!(j["name"], "My Library");
    assert!(j.get("notice").is_none());

    let targets = j["targets"].as_array().unwrap();
    let levels: Vec<(String, i64)> = targets
        .iter()
        .map(|t| {
            (
                t["id"].as_str().unwrap().to_owned(),
                t["level"].as_i64().unwrap(),
            )
        })
        .collect();
    assert_eq!(
        levels,
        vec![
            ("L1".to_owned(), 0),
            ("CCOLLAAA1".to_owned(), 1),
            ("CCOLLAAA2".to_owned(), 2)
        ]
    );
    assert!(targets.iter().all(|t| t["filesEditable"] == true));

    let mut tag_names: Vec<String> = j["tags"]["L1"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["tag"].as_str().unwrap().to_owned())
        .collect();
    tag_names.sort();
    assert_eq!(tag_names, vec!["imaging", "ml"]);
}

#[test]
fn the_collection_the_ui_has_selected_is_reported_and_bad_selections_are_refused() {
    let db = library_with_tree_and_tags();
    let state = ConnectorState::new();

    let set = handle_ui_api(
        &db,
        &state,
        &ui_req(
            "POST",
            "/api/ui/selection",
            Some(json!({ "kind": "collection", "key": "COLLAAA2" })),
        ),
    )
    .unwrap();
    assert_eq!(set.status, 200);
    let resp = selected_collection_response(&db, &state).unwrap();
    assert_eq!(resp.id.as_deref(), Some("CCOLLAAA2"));
    assert_eq!(resp.name, "Sub");

    let bad = handle_ui_api(
        &db,
        &state,
        &ui_req(
            "POST",
            "/api/ui/selection",
            Some(json!({ "kind": "collection" })),
        ),
    )
    .unwrap();
    assert_eq!(bad.status, 400);
    // a refused selection leaves the previous one in place
    assert_eq!(
        selected_collection_response(&db, &state)
            .unwrap()
            .id
            .as_deref(),
        Some("CCOLLAAA2")
    );

    let trash = handle_ui_api(
        &db,
        &state,
        &ui_req(
            "POST",
            "/api/ui/selection",
            Some(json!({ "kind": "trash" })),
        ),
    )
    .unwrap();
    assert_eq!(trash.status, 200);
    assert_eq!(selected_collection_response(&db, &state).unwrap().id, None);

    let got = handle_ui_api(&db, &state, &ui_req("GET", "/api/ui/selection", None)).unwrap();
    let gj: Value = serde_json::from_slice(&got.body).unwrap();
    assert_eq!(gj["selection"]["kind"], "trash");
}

#[test]
fn only_a_selection_in_a_group_is_forgotten() {
    let db = library_with_tree_and_tags();
    let group = GroupInfo { group_id: 777, name: "Lab".into(), editable: true, files_editable: true, version: 1 };
    let group = upsert_group_library(&db, &group).unwrap().id;
    let state = ConnectorState::new();
    assert!(state.set_selection(&json!({ "kind": "collection", "key": "COLLAAA2" })));
    leave_group_selection(&db, &state);
    assert_eq!(open_target(&db, &state).unwrap().collection_key(), Some("COLLAAA2"));
    assert!(state.set_selection(&json!({ "kind": "library", "libraryId": group })));
    leave_group_selection(&db, &state);
    assert_eq!(state.get_selection(), UiSelection::default());
}
