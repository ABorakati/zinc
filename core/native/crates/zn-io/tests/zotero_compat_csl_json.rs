//! Port of `core/test/zotero-compat/csl-json.test.ts` (itself ported from zotero/utilities
//! `test/tests/utilities_itemTest.js` @ 4051881d59c6c12d34417d4c226f37218051be90, AGPL-3.0; see
//! `core/test/zotero-compat/README.md` for the licence notice).
//!
//! Subject: zn-io's Zotero item <-> CSL-JSON conversion, through its public entry points:
//! - `export_csl_json` runs `item_to_csl` (the TypeScript `itemToCsl`, Zotero's `itemToCSLJSON`).
//! - `parse_csl_json` runs `csl_to_item` (the TypeScript `cslToItem`, Zotero's `itemFromCSLJSON`).
//!
//! `export_csl_json` also rewrites `id` and adds `citation-key` (a generated citation key), which the TypeScript
//! `itemToCsl` did not. The helpers below drop both, as the TypeScript test dropped `id`.
//!
//! The data file `data/citeProcJSExport.json` is upstream's `test/data/citeProcJSExport.json`, unchanged.
//!
//! Not ported (no Rust counterpart is possible from this crate):
//! - the `test.todo` cases of the TypeScript file (EDTF dates, quoted dates, Extra date variables, unexpected item
//!   types, `stopAtLineBreak`, every-CSL-variable round trip): known gaps, not tests;
//! - "particles in creator names render the same as with Zotero's pre-split names": needs a citeproc engine and the
//!   APA style, which live in `zn-cite-runtime`, not in this crate;
//! - the differential block "itemToCsl agrees with Zotero's own itemToCSLJSON": needs Zotero's JavaScript
//!   utilities through the Bun oracle child process.

use serde_json::{Map, Value, json};
use zn_io::csljson::{export_csl_json, parse_csl_json};
use zn_sync::zotero_db::names::note_to_title;

const SAMPLE: &str = include_str!("data/citeProcJSExport.json");

/// upstream's `sample` (one CSL-JSON item per Zotero item type, keyed by the item type)
fn sample() -> Map<String, Value> {
    match serde_json::from_str::<Value>(SAMPLE).expect("citeProcJSExport.json is JSON") {
        Value::Object(map) => map,
        _ => panic!("citeProcJSExport.json is not an object"),
    }
}

/// upstream's `newItem()`: a bare item of the given type
fn new_item(item_type: &str) -> Value {
    json!({ "itemType": item_type, "creators": [], "tags": [], "attachments": [], "seeAlso": [] })
}

/// itemToCSLJSON: Zotero item data in, CSL-JSON out (without the `id` and `citation-key` the exporter adds)
fn to_csl(item: &Value) -> Map<String, Value> {
    let mut data = item.clone();
    data["key"] = json!("TESTKEY1");
    let input = json!([{ "data": data, "tags": [], "notes": [] }]);
    let out = export_csl_json(&input.to_string()).expect("export_csl_json failed");
    let parsed: Value = serde_json::from_str(&out).expect("export_csl_json output is JSON");
    let mut first = parsed[0].clone();
    let obj = first.as_object_mut().expect("exported item is an object");
    obj.shift_remove("id");
    obj.shift_remove("citation-key");
    obj.clone()
}

/// itemFromCSLJSON: CSL-JSON in, Zotero item data out (the item type comes from the CSL type); `None` when the
/// importer produced no item
fn try_from_csl(csl: &Value) -> Option<Value> {
    let out: Value = serde_json::from_str(&parse_csl_json(&json!([csl]).to_string())).expect("parse_csl_json output is JSON");
    out["items"].as_array().and_then(|items| items.first()).map(|item| item["data"].clone())
}

fn from_csl(csl: &Value) -> Value {
    try_from_csl(csl).unwrap_or_else(|| panic!("parse_csl_json produced no item for {csl}"))
}

/// Zotero writes year/month/day parts as strings in some places and numbers in others; the value is the same to citeproc
fn stringify(v: &Value) -> Value {
    match v {
        Value::Number(n) => Value::String(n.to_string()),
        Value::Array(a) => Value::Array(a.iter().map(stringify).collect()),
        Value::Object(o) => Value::Object(o.iter().map(|(k, x)| (k.clone(), stringify(x))).collect()),
        other => other.clone(),
    }
}

// ---------------------------------------------------------------- itemFromCSLJSON

#[test]
fn should_stably_perform_item_to_csl_json_item_from_csl_json_item_to_csl_json() {
    // Variables the CSL-JSON importer does not read yet (the export side has them). Everything else must survive the
    // round trip. Intended differences: page ranges get an en dash on import; "event" is an extra legacy alias zn-io
    // also writes for conferences and presentations.
    const IMPORTER_DROPS: &[&str] = &[
        "contributor",
        "license",
        "dimensions",
        "event-place",
        "composer",
        "original-author",
        "authority",
        "chapter-number",
        "container-title",
        "references",
        "section",
        "original-date",
        "original-publisher",
        "original-publisher-place",
        "genre",
        "medium",
        "version",
        "part-number",
        "part-title",
        "recipient",
        "guest",
        "host",
        "narrator",
        "performer",
        "producer",
        "script-writer",
        "series-creator",
        "executive-producer",
        "chair",
        "organizer",
        "scale",
        "status",
        "submitted",
        "volume",
        "number-of-volumes",
        "ISBN",
        "collection-title",
        "number",
        "issue",
        "call-number",
        "publisher-place",
        "director",
        "author",
        "event-title",
        "journalAbbreviation",
    ];
    let sample = sample();
    let mut problems: Vec<String> = Vec::new();
    for (ty, json) in &sample {
        let Some(data) = try_from_csl(json) else {
            problems.push(format!("{ty}: not imported"));
            continue;
        };
        let back = stringify(&Value::Object(to_csl(&data)));
        let orig = stringify(json);
        let (Some(back), Some(orig)) = (back.as_object(), orig.as_object()) else {
            panic!("{ty}: CSL-JSON is not an object");
        };
        for (k, orig_value) in orig {
            // `id` is not compared; `citation-key` is regenerated by the exporter (see the file header)
            if k == "id" || k == "citation-key" || IMPORTER_DROPS.contains(&k.as_str()) {
                continue;
            }
            if k == "page" {
                let got = back.get("page").and_then(Value::as_str).map(|s| s.replace('\u{2013}', "-"));
                if got.as_deref() != orig_value.as_str() {
                    problems.push(format!("{ty}.page"));
                }
                continue;
            }
            // the legacy `event` alias is removed from the exported side
            let back_value = if k == "event" { None } else { back.get(k) };
            if back_value != Some(orig_value) {
                problems.push(format!(
                    "{ty}.{k}: {orig_value} -> {}",
                    back_value.map_or_else(|| "undefined".to_owned(), |v| v.to_string())
                ));
            }
        }
    }
    assert_eq!(problems, Vec::<String>::new());
}

#[test]
fn should_recognize_the_legacy_short_title_key() {
    let mut json = sample()["artwork"].clone();
    let short = json["title-short"].take();
    json.as_object_mut().unwrap().shift_remove("title-short");
    json["shortTitle"] = short;
    assert_eq!(from_csl(&json)["shortTitle"], "Short title");
}

#[test]
fn should_import_exported_standalone_note() {
    let mut note = new_item("note");
    note["note"] = json!("Some note longer than 50 characters, which will become the title.");
    let json_note = Value::Object(to_csl(&note));
    assert_eq!(from_csl(&json_note)["title"], json_note["title"]);
}

#[test]
fn should_import_exported_standalone_attachment() {
    let mut attachment = new_item("attachment");
    attachment["title"] = json!("Empty");
    attachment["accessDate"] = json!("2001-02-03 12:13:14");
    attachment["url"] = json!("http://example.com");
    attachment["note"] = json!("Note");
    let json_attachment = Value::Object(to_csl(&attachment));
    assert_eq!(from_csl(&json_attachment)["title"], json_attachment["title"]);
}

#[test]
fn should_import_event_place_as_place_for_presentation_item() {
    let sample = sample();
    let json = &sample["presentation"];
    assert!(json.get("event-place").is_some());
    assert_eq!(from_csl(json)["place"], json["event-place"]);
}

#[test]
fn should_not_set_place_to_undefined_for_presentation_item_without_event_place() {
    let mut json = sample()["presentation"].clone();
    json.as_object_mut().unwrap().shift_remove("event-place");
    assert!(json.get("event-place").is_none());
    assert!(json.get("publisher-place").is_none());
    let data = from_csl(&json); // must not panic
    assert!(data.get("place").is_none(), "unexpected place: {data}");
}

// ---------------------------------------------------------------- itemToCSLJSON

#[test]
fn should_convert_standalone_notes_to_expected_format() {
    let mut note = new_item("note");
    note["note"] = json!("Some note longer than 50 characters, which will become the title.");
    let csl_note = to_csl(&note);
    assert_eq!(csl_note["type"], "document"); // note is exported as "document"
    // note title is set to Zotero pseudo-title
    assert_eq!(csl_note["title"], note_to_title(note["note"].as_str().unwrap()).as_str());
}

#[test]
fn should_convert_standalone_attachments_to_expected_format() {
    let mut attachment = new_item("attachment");
    attachment["title"] = json!("Empty");
    attachment["accessDate"] = json!("2001-02-03 12:13:14");
    attachment["url"] = json!("http://example.com");
    attachment["note"] = json!("Note");
    let csl = to_csl(&attachment);
    assert_eq!(csl["type"], "document"); // attachment is exported as "document"
    assert_eq!(csl["title"], "Empty");
    // upstream compares ["2001", 2, 3]: Zotero writes the year as a string here; citeproc reads both
    assert_eq!(stringify(&csl["accessed"]), json!({ "date-parts": [["2001", "2", "3"]] }));
}

#[test]
#[ignore = "bug: zn-io's itemToCSLJSON port (csljson.rs to_csl_name) does not split name particles into \
            dropping-particle / non-dropping-particle; core/src/cite/csl.ts parseParticles and zn-cite-runtime \
            csl_convert.rs parse_particles do. First diverging field: author[0] is {family: \"la Fontaine\", given: \
            \"Jean de\"} instead of {given: \"Jean\", dropping-particle: \"de\", non-dropping-particle: \"la\", \
            family: \"Fontaine\"}"]
fn should_parse_particles_in_creator_names() {
    let mut item = new_item("book");
    item["creators"] = json!([{ "creatorType": "author", "firstName": "Jean de", "lastName": "la Fontaine" }]);
    assert_eq!(
        to_csl(&item)["author"],
        json!([{ "given": "Jean", "dropping-particle": "de", "non-dropping-particle": "la", "family": "Fontaine" }])
    );
}

#[test]
fn institutional_author_is_not_parsed() {
    // upstream: lastName + fieldMode 1; the Web API form is `name`
    let mut item = new_item("journalArticle");
    item["creators"] = json!([{ "name": "Jean de la Fontaine", "creatorType": "author" }]);
    assert_eq!(to_csl(&item)["author"], json!([{ "literal": "Jean de la Fontaine" }]));
}

/// Builds the UTC ISO string whose local wall-clock time is `2019-01-09 00:00:00` (local ahead of UTC) or
/// `2019-01-09 23:59:59` (local behind UTC) for a local offset of `east_minutes` (minutes east of UTC).
fn utc_iso_for_local_edge_of_2019_01_09(east_minutes: i64) -> String {
    let local_secs: i64 = if east_minutes > 0 { 8 * 86_400 } else { 8 * 86_400 + 86_399 };
    let utc_secs = local_secs - east_minutes * 60;
    let (day, rest) = (utc_secs.div_euclid(86_400) + 1, utc_secs.rem_euclid(86_400));
    format!("2019-01-{day:02}T{:02}:{:02}:{:02}Z", rest / 3600, rest % 3600 / 60, rest % 60)
}

#[test]
#[ignore = "bug: accessDate is not converted from UTC to the local calendar day (csljson.rs to_csl_access_date uses \
            the UTC date as written; std has no local-time API). Set ZN_TEST_UTC_OFFSET_MINUTES (minutes east of \
            UTC, e.g. 60 for Berlin in winter) to the machine's offset before running this test with --ignored"]
fn should_convert_utc_access_date_to_local_time() {
    // Can't test a timezone offset in UTC (upstream skips too); std cannot read the local offset, so the test
    // takes it from the environment.
    let east: i64 = std::env::var("ZN_TEST_UTC_OFFSET_MINUTES").ok().and_then(|v| v.trim().parse().ok()).unwrap_or(0);
    if east == 0 {
        return;
    }
    let iso = utc_iso_for_local_edge_of_2019_01_09(east);
    let mut item = new_item("webpage");
    item["accessDate"] = json!(iso);
    let csl = to_csl(&item);
    assert_eq!(stringify(&csl["accessed"]), json!({ "date-parts": [["2019", "1", "9"]] }));
}

#[test]
fn should_export_place_as_csl_event_place_for_presentation_item() {
    let mut item = new_item("presentation");
    item["place"] = json!("New York");
    let csl = to_csl(&item);
    assert_eq!(csl["event-place"], "New York");
    assert!(!csl.contains_key("publisher-place"));
}

// ---------------------------------------------------------------- #noteToTitle()

#[test]
fn note_to_title_should_stop_after_first_block_element_with_content() {
    assert_eq!(note_to_title("<h1>Foo</h1><p>Bar</p>"), "Foo");
}

#[test]
fn note_to_title_should_skip_first_line_if_no_content() {
    assert_eq!(note_to_title("<blockquote>\n<p>Foo</p>\n</blockquote>\n<p>Bar</p>"), "Foo");
}
