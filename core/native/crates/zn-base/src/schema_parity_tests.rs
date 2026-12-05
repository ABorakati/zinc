// Ported from core/test/zotero-compat/schema.test.ts (the parts that read only the shipped schema data).
// Included into `schema::parity_tests`; private items such as `RAW_SCHEMA_JSON` come from `super::*`.
//
// Not ported: "shipped schema.json equals the vendored copy" (it compares with core/vendor, which Rust tests
// must not read) and the `getDirection` todo (a UI concern, `test.todo` in TS as well).

use serde_json::{json, Value};

fn raw_schema() -> Value {
    serde_json::from_str(RAW_SCHEMA_JSON).unwrap()
}

/// Zotero.ItemFields.getBaseIDFromTypeAndField: the base field of a type's field (a base field is its own base).
fn base_for(item_type: &str, field: &str) -> Option<String> {
    let schemas = item_type_schemas();
    let t = schemas.get(item_type)?;
    if let Some(b) = t.field_to_base.get(field) {
        return Some(b.clone());
    }
    let is_base = schemas
        .values()
        .any(|s| s.field_to_base.values().any(|b| b == field));
    if is_base && (t.direct_fields.contains(field) || t.field_to_base.values().any(|b| b == field))
    {
        return Some(field.to_owned());
    }
    None
}

fn date_fields() -> std::collections::HashSet<String> {
    raw_schema()["meta"]["fields"]
        .as_object()
        .unwrap()
        .iter()
        .filter(|(_, v)| v["type"] == "date")
        .map(|(k, _)| k.clone())
        .collect()
}

fn is_date(field: &str) -> bool {
    let dates = date_fields();
    if dates.contains(field) {
        return true;
    }
    item_type_schemas().values().any(|s| {
        s.field_to_base
            .get(field)
            .is_some_and(|b| dates.contains(b))
    })
}

fn map(v: Value) -> Map<String, Value> {
    v.as_object().unwrap().clone()
}

#[test]
fn every_item_type_has_a_csl_type() {
    let raw = raw_schema();
    let csl_types: std::collections::HashSet<String> = raw["csl"]["types"]
        .as_object()
        .unwrap()
        .values()
        .flat_map(|v| {
            v.as_array()
                .unwrap()
                .iter()
                .map(|s| s.as_str().unwrap().to_owned())
        })
        .collect();
    let item_types = raw["itemTypes"].as_array().unwrap();
    assert!(item_types.len() > 30);
    for t in item_types {
        let name = t["itemType"].as_str().unwrap();
        // An annotation is a PDF/EPUB highlight, not a citable item: it has no CSL type
        // (the old TypeScript schema test also leaves it out of the item types it exposes).
        if name == "annotation" {
            continue;
        }
        assert!(csl_types.contains(name), "item type {name} has no CSL type");
    }
}

#[test]
fn base_field_lookup_for_type_and_field() {
    // base-mapped field
    assert_eq!(
        base_for("audioRecording", "label").as_deref(),
        Some("publisher")
    );
    // base field of a type that has it directly
    assert_eq!(base_for("book", "publisher").as_deref(), Some("publisher"));
    // base field of a type that only has a field mapped onto it
    assert_eq!(base_for("hearing", "number").as_deref(), Some("number"));
    // a field that no base maps
    assert_eq!(base_for("audioRecording", "runningTime"), None);
    // invalid type/field combination
    assert_eq!(base_for("note", "runningTime"), None);
}

#[test]
fn base_and_mapped_date_fields_are_dates() {
    for f in ["date", "dateDecided", "originalDate", "priorityDate"] {
        assert!(is_date(f), "{f} must be a date field");
    }
    assert!(!is_date("title"));
}

#[test]
fn canonical_field_resolves_case_insensitively_including_base_mapped_fields() {
    assert_eq!(
        canonical_field("PUBLICATIONTITLE"),
        Some("publicationTitle")
    );
    assert_eq!(canonical_field("caseName"), Some("caseName"));
    assert_eq!(canonical_field("nosuchfield"), None);
}

#[test]
fn convert_item_type_between_regular_types_keeps_shared_fields() {
    let (data, dropped) = convert_item_type(
        &map(json!({ "itemType": "book", "title": "T" })),
        "journalArticle",
    )
    .unwrap();
    assert_eq!(data["itemType"], "journalArticle");
    assert_eq!(data["title"], "T");
    assert!(dropped.is_empty());
}

#[test]
fn convert_item_type_refuses_to_turn_a_regular_item_into_an_attachment() {
    let err = convert_item_type(&map(json!({ "itemType": "book" })), "attachment").unwrap_err();
    assert!(
        err.to_string()
            .contains("cannot change item type from book to attachment"),
        "{err}"
    );
}

#[test]
fn convert_item_type_moves_a_field_to_the_same_base_field_and_reports_dropped() {
    let (data, dropped) = convert_item_type(
        &map(json!({ "itemType": "audioRecording", "label": "Blue Note", "runningTime": "3:00" })),
        "book",
    )
    .unwrap();
    assert_eq!(data["publisher"], "Blue Note"); // label -> publisher
    assert!(data.get("label").is_none());
    assert!(dropped.contains(&"runningTime".to_owned())); // book has no running time
    assert!(data.get("runningTime").is_none());
}

#[test]
fn convert_item_type_maps_a_missing_creator_type_to_the_primary_one() {
    let (data, _) = convert_item_type(
        &map(json!({
            "itemType": "book",
            "creators": [
                { "creatorType": "bookAuthor", "name": "X" },
                { "creatorType": "author", "name": "Y" }
            ]
        })),
        "film",
    )
    .unwrap();
    let kinds: Vec<&str> = data["creators"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| c["creatorType"].as_str().unwrap())
        .collect();
    assert_eq!(kinds, ["director", "director"]);
}

#[test]
fn has_item_type_only_for_types_that_exist() {
    assert!(has_item_type("book"));
    assert!(!has_item_type("nosuchtype"));
}
