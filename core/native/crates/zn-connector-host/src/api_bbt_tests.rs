//! Tests of the `/api/bbt/*` routes (settings, formula, keys, pin, unpin, refresh, cite), ported from
//! `core/test/bbt/autoexport.test.ts` ("HTTP API") and `core/test/bbt/keys.test.ts` (pins, formula check, settings).

use super::*;

fn call(db: &RusqliteBackend, method: &str, path: &str, body: Option<Value>) -> (u16, Value) {
    let mut headers = BTreeMap::new();
    let bytes = body.map(|b| serde_json::to_vec(&b).expect("encode body"));
    if bytes.is_some() {
        headers.insert("Content-Type".to_owned(), "application/json".to_owned());
    }
    let r = forward_api(
        &mut &*db,
        ApiCall {
            http: method.to_owned(),
            path: path.to_owned(),
            headers,
            body: bytes,
        },
        None,
    );
    (
        r.status,
        serde_json::from_slice(&r.body).unwrap_or(Value::Null),
    )
}

fn paper(title: &str) -> Value {
    json!({
        "itemType": "journalArticle",
        "title": title,
        "creators": [{ "creatorType": "author", "firstName": "Ann", "lastName": "Smith" }],
        "date": "2020"
    })
}

fn create(db: &RusqliteBackend, data: Value) -> String {
    let (status, body) = call(db, "POST", "/api/items", Some(json!({ "data": data })));
    assert_eq!(status, 201, "{body}");
    body["data"]["key"]
        .as_str()
        .expect("created item key")
        .to_owned()
}

fn stored(db: &RusqliteBackend, key: &str) -> Value {
    let rows = db
        .query_rows(
            "SELECT data FROM items WHERE key = ?",
            &[SqlValue::Text(key.to_owned())],
        )
        .expect("read item");
    serde_json::from_str(rows[0].get_str("data").expect("item data")).expect("item JSON")
}

fn keys_of(db: &RusqliteBackend, items: &[&str]) -> Value {
    let (status, body) = call(
        db,
        "GET",
        &format!("/api/bbt/keys?items={}", items.join(",")),
        None,
    );
    assert_eq!(status, 200, "{body}");
    body["keys"].clone()
}

#[test]
fn settings_route_round_trips_and_rejects_bad_values() {
    let db = RusqliteBackend::open_library(":memory:").expect("library");

    let (status, defaults) = call(&db, "GET", "/api/bbt/settings", None);
    assert_eq!(status, 200);
    assert_eq!(
        defaults["citekeyFormat"],
        "auth.lower + shorttitle(3,3) + year"
    );
    assert_eq!(defaults["quickCopy"], "latex");

    let (status, saved) = call(
        &db,
        "POST",
        "/api/bbt/settings",
        Some(json!({ "patch": { "quickCopy": "pandoc", "autoExportDelay": 2 } })),
    );
    assert_eq!(status, 200, "{saved}");
    assert_eq!(saved["settings"]["quickCopy"], "pandoc");
    assert_eq!(saved["settings"]["autoExportDelay"], 2.0);
    let (_, again) = call(&db, "GET", "/api/bbt/settings", None);
    assert_eq!(again["quickCopy"], "pandoc");
    assert_eq!(
        again["citekeyFormat"], "auth.lower + shorttitle(3,3) + year",
        "other settings keep their defaults"
    );

    // A body without a `patch` wrapper is the patch itself.
    let (status, bare) = call(
        &db,
        "POST",
        "/api/bbt/settings",
        Some(json!({ "citeCommand": "citep" })),
    );
    assert_eq!(status, 200, "{bare}");
    assert_eq!(bare["settings"]["citeCommand"], "citep");

    let reject = |patch: Value, needle: &str| {
        let (status, body) = call(
            &db,
            "POST",
            "/api/bbt/settings",
            Some(json!({ "patch": patch })),
        );
        assert_eq!(status, 400, "{needle}: {body}");
        assert!(
            body["error"].as_str().unwrap_or("").contains(needle),
            "{needle}: {body}"
        );
    };
    reject(json!({ "nope": 1 }), "unknown setting");
    reject(json!({ "citekeyFold": "yes" }), "citekeyFold");
    reject(json!({ "citekeyFormat": "auth.nope" }), "invalid formula");
    reject(json!({ "postfix": "nothing" }), "postfix");
    reject(json!({ "doiAndUrl": "sideways" }), "doiAndUrl");
    reject(json!({ "autoExportDelay": -1 }), "autoExportDelay");

    // A rejected patch stores nothing, not even its valid part.
    reject(json!({ "quickCopy": "key", "nope": 1 }), "unknown setting");
    let (_, after) = call(&db, "GET", "/api/bbt/settings", None);
    assert_eq!(after["quickCopy"], "pandoc");
}

#[test]
fn formula_route_checks_and_previews_a_formula() {
    let db = RusqliteBackend::open_library(":memory:").expect("library");
    let a = create(&db, paper("Alpha beta gamma"));

    let (status, ok) = call(
        &db,
        "POST",
        "/api/bbt/formula",
        Some(json!({ "formula": "auth.lower + year" })),
    );
    assert_eq!(status, 200);
    assert_eq!(ok["ok"], true);
    assert_eq!(
        ok["preview"], "smith2020",
        "the sample item is a Smith article of 2020"
    );

    let (_, bad_filter) = call(
        &db,
        "POST",
        "/api/bbt/formula",
        Some(json!({ "formula": "auth.bogus" })),
    );
    assert_eq!(bad_filter["ok"], false);
    assert!(
        bad_filter["error"]
            .as_str()
            .unwrap_or("")
            .contains("unknown filter"),
        "{bad_filter}"
    );

    let (_, previewed) = call(
        &db,
        "POST",
        "/api/bbt/formula",
        Some(json!({ "formula": "auth.upper + year", "itemKey": a })),
    );
    assert_eq!(previewed["ok"], true);
    assert_eq!(previewed["preview"], "SMITH2020");

    for broken in ["(", "nope"] {
        let (status, body) = call(
            &db,
            "POST",
            "/api/bbt/formula",
            Some(json!({ "formula": broken })),
        );
        assert_eq!(status, 200, "{broken}");
        assert_eq!(body["ok"], false, "{broken}: {body}");
    }

    let (status, _) = call(&db, "POST", "/api/bbt/formula", Some(json!({ "other": 1 })));
    assert_eq!(status, 400, "the formula is required");
}

#[test]
fn keys_pin_unpin_refresh_and_cite_flow() {
    let db = RusqliteBackend::open_library(":memory:").expect("library");
    let a = create(&db, paper("Alpha beta gamma"));
    let note = create(
        &db,
        json!({ "itemType": "note", "note": "<p>n</p>", "parentItem": a }),
    );

    // keys: a regular item has one, a note has none
    let keys = keys_of(&db, &[&a, &note]);
    assert_eq!(
        keys[&a],
        json!({ "key": "smithAlphaBetaGamma2020", "pinned": false })
    );
    assert!(keys[&note].is_null());

    // pin: the key moves into the Citation Key field
    let (status, pinned) = call(&db, "POST", "/api/bbt/pin", Some(json!({ "itemKey": a })));
    assert_eq!(status, 200, "{pinned}");
    assert_eq!(
        pinned,
        json!({ "key": "smithAlphaBetaGamma2020", "pinned": true })
    );
    assert_eq!(stored(&db, &a)["citationKey"], "smithAlphaBetaGamma2020");

    // ...and survives an edit of the item
    let (status, _) = call(
        &db,
        "PATCH",
        &format!("/api/items/{a}"),
        Some(json!({ "data": { "title": "A completely different title" } })),
    );
    assert_eq!(status, 200);
    assert_eq!(
        keys_of(&db, &[&a])[&a],
        json!({ "key": "smithAlphaBetaGamma2020", "pinned": true })
    );

    // unpin: the field is cleared and the key is generated again
    let (status, unpinned) = call(&db, "POST", "/api/bbt/unpin", Some(json!({ "itemKey": a })));
    assert_eq!(status, 200, "{unpinned}");
    assert_eq!(unpinned["pinned"], false);
    let fresh = unpinned["key"].as_str().unwrap_or("");
    assert!(
        fresh.starts_with("smith") && fresh.ends_with("2020"),
        "a fresh key from the new title: {unpinned}"
    );
    assert_eq!(stored(&db, &a)["citationKey"].as_str().unwrap_or(""), "");
}

#[test]
fn formula_change_counts_stale_keys_and_refresh_updates_them() {
    let db = RusqliteBackend::open_library(":memory:").expect("library");
    let a = create(&db, paper("Alpha beta gamma"));
    assert_eq!(keys_of(&db, &[&a])[&a]["key"], "smithAlphaBetaGamma2020");

    let (status, saved) = call(
        &db,
        "POST",
        "/api/bbt/settings",
        Some(json!({ "patch": { "citekeyFormat": "auth.lower + year" } })),
    );
    assert_eq!(status, 200, "{saved}");
    assert_eq!(saved["staleKeys"], 1);
    assert!(saved["formulaError"].is_null());
    // The key is left alone until a refresh asks for it.
    assert_eq!(keys_of(&db, &[&a])[&a]["key"], "smithAlphaBetaGamma2020");

    let (status, refreshed) = call(
        &db,
        "POST",
        "/api/bbt/refresh",
        Some(json!({ "items": [a] })),
    );
    assert_eq!(status, 200, "{refreshed}");
    assert_eq!(refreshed["updated"], 1);
    assert_eq!(keys_of(&db, &[&a])[&a]["key"], "smith2020");

    // Saving a setting that does not touch the formula leaves nothing stale.
    let (_, quiet) = call(
        &db,
        "POST",
        "/api/bbt/settings",
        Some(json!({ "patch": { "quickCopy": "key" } })),
    );
    assert_eq!(quiet["staleKeys"], 0);

    let (status, all) = call(&db, "POST", "/api/bbt/refresh", Some(json!({})));
    assert_eq!(status, 200);
    assert_eq!(
        all["updated"], 1,
        "without items every regular item is refreshed"
    );

    let (status, _) = call(
        &db,
        "POST",
        "/api/bbt/refresh",
        Some(json!({ "items": "not an array" })),
    );
    assert_eq!(status, 400);
}

#[test]
fn cite_route_follows_the_quick_copy_settings() {
    let db = RusqliteBackend::open_library(":memory:").expect("library");
    let a = create(&db, paper("Alpha beta gamma"));
    call(
        &db,
        "POST",
        "/api/bbt/settings",
        Some(json!({ "patch": { "citekeyFormat": "auth.lower + year" } })),
    );

    let (status, pandoc) = call(
        &db,
        "POST",
        "/api/bbt/cite",
        Some(json!({ "items": [a], "format": "pandoc" })),
    );
    assert_eq!(status, 200, "{pandoc}");
    assert_eq!(
        pandoc["text"], "[@smith2020]",
        "Quick Copy pandoc is the bracketed form"
    );

    let (_, latex) = call(&db, "POST", "/api/bbt/cite", Some(json!({ "items": [a] })));
    assert_eq!(
        latex["text"], "\\cite{smith2020}",
        "the default quick copy format is latex"
    );

    let (_, command) = call(
        &db,
        "POST",
        "/api/bbt/cite",
        Some(json!({ "items": [a], "format": "latex", "command": "citep" })),
    );
    assert_eq!(command["text"], "\\citep{smith2020}");

    call(
        &db,
        "POST",
        "/api/bbt/settings",
        Some(json!({ "patch": { "citeCommand": "parencite" } })),
    );
    let (_, from_settings) = call(&db, "POST", "/api/bbt/cite", Some(json!({ "items": [a] })));
    assert_eq!(from_settings["text"], "\\parencite{smith2020}");

    let (status, _) = call(
        &db,
        "POST",
        "/api/bbt/cite",
        Some(json!({ "items": [a], "format": "nonsense" })),
    );
    assert_eq!(status, 400);
    let (status, _) = call(&db, "POST", "/api/bbt/cite", Some(json!({ "items": "x" })));
    assert_eq!(status, 400);
    let (status, none) = call(
        &db,
        "POST",
        "/api/bbt/cite",
        Some(json!({ "items": ["ZZZZZZZZ"] })),
    );
    assert_eq!(status, 404, "none of the items has a key: {none}");
}

#[test]
fn pin_with_an_explicit_key_cleans_the_extra_lines_and_rejects_invalid_keys() {
    let db = RusqliteBackend::open_library(":memory:").expect("library");
    let mut data = paper("Alpha beta gamma");
    data["extra"] = json!("Citation Key: old\nkeep: me");
    let a = create(&db, data);
    assert_eq!(
        keys_of(&db, &[&a])[&a],
        json!({ "key": "old", "pinned": true }),
        "the Extra line pins"
    );

    let (status, pinned) = call(
        &db,
        "POST",
        "/api/bbt/pin",
        Some(json!({ "itemKey": a, "key": "custom2020" })),
    );
    assert_eq!(status, 200, "{pinned}");
    assert_eq!(pinned, json!({ "key": "custom2020", "pinned": true }));
    let item = stored(&db, &a);
    assert_eq!(item["extra"], "keep: me", "the field is the single source");
    assert_eq!(item["citationKey"], "custom2020");

    let (status, bad) = call(
        &db,
        "POST",
        "/api/bbt/pin",
        Some(json!({ "itemKey": a, "key": "bad key{" })),
    );
    assert_eq!(status, 400, "{bad}");
    assert_eq!(
        stored(&db, &a)["citationKey"],
        "custom2020",
        "a rejected key changes nothing"
    );

    let (status, _) = call(&db, "POST", "/api/bbt/pin", Some(json!({ "key": "x" })));
    assert_eq!(status, 400, "itemKey is required");

    let note = create(
        &db,
        json!({ "itemType": "note", "note": "<p>n</p>", "parentItem": a }),
    );
    let (status, _) = call(
        &db,
        "POST",
        "/api/bbt/pin",
        Some(json!({ "itemKey": note })),
    );
    assert_eq!(status, 404, "a note has no key to pin");
}

#[test]
fn unpin_removes_the_field_and_the_extra_line_and_makes_a_fresh_key() {
    let db = RusqliteBackend::open_library(":memory:").expect("library");

    let mut with_field = paper("Alpha beta gamma");
    with_field["citationKey"] = json!("pinned1");
    let a = create(&db, with_field);
    assert_eq!(
        keys_of(&db, &[&a])[&a],
        json!({ "key": "pinned1", "pinned": true })
    );
    let (status, fresh) = call(&db, "POST", "/api/bbt/unpin", Some(json!({ "itemKey": a })));
    assert_eq!(status, 200, "{fresh}");
    assert_eq!(
        fresh,
        json!({ "key": "smithAlphaBetaGamma2020", "pinned": false })
    );
    assert_eq!(stored(&db, &a)["citationKey"].as_str().unwrap_or(""), "");

    let mut with_extra = paper("Other title");
    with_extra["extra"] = json!("Citation Key: viaExtra\nkeep: x");
    let b = create(&db, with_extra);
    assert_eq!(
        keys_of(&db, &[&b])[&b],
        json!({ "key": "viaExtra", "pinned": true })
    );
    let (status, fresh_b) = call(&db, "POST", "/api/bbt/unpin", Some(json!({ "itemKey": b })));
    assert_eq!(status, 200, "{fresh_b}");
    assert_eq!(fresh_b["pinned"], false);
    assert_eq!(stored(&db, &b)["extra"], "keep: x");

    let (status, _) = call(
        &db,
        "POST",
        "/api/bbt/unpin",
        Some(json!({ "itemKey": "ZZZZZZZZ" })),
    );
    assert_eq!(status, 404);
}

#[test]
fn export_pipeline_uses_generated_and_pinned_keys_and_names_the_files() {
    let db = RusqliteBackend::open_library(":memory:").expect("library");
    create(&db, paper("Deep learning for radiology"));
    let mut pinned = paper("Deep learning for radiology");
    pinned["citationKey"] = json!("pinned2020");
    pinned["date"] = json!("2020-06-01");
    create(&db, pinned);

    let export = |format: &str| {
        let (status, body) = call(
            &db,
            "POST",
            "/api/io/export",
            Some(json!({ "format": format })),
        );
        assert_eq!(status, 200, "{format}: {body}");
        body
    };

    let biblatex = export("betterbiblatex");
    assert_eq!(biblatex["filename"], "My Library.bib");
    assert_eq!(biblatex["count"], 2);
    let text = biblatex["text"].as_str().expect("export text");
    assert!(
        text.contains("@article{smithDeepLearningRadiology2020,"),
        "{text}"
    );
    assert!(text.contains("@article{pinned2020,"), "{text}");

    assert!(export("betterbibtex")["text"]
        .as_str()
        .unwrap_or("")
        .contains("@article{pinned2020,"));

    let csl = export("bettercsljson");
    let parsed: Value =
        serde_json::from_str(csl["text"].as_str().expect("CSL JSON text")).expect("valid JSON");
    let mut ids: Vec<String> = parsed
        .as_array()
        .expect("an array")
        .iter()
        .map(|x| x["id"].as_str().unwrap_or("").to_owned())
        .collect();
    ids.sort();
    assert_eq!(
        ids,
        vec![
            "pinned2020".to_owned(),
            "smithDeepLearningRadiology2020".to_owned()
        ]
    );

    assert_eq!(export("bettercslyaml")["filename"], "My Library.yml");

    // The plain bibtex and biblatex exports still work next to the Better ones.
    for plain in ["bibtex", "biblatex"] {
        assert!(
            export(plain)["text"]
                .as_str()
                .unwrap_or("")
                .contains("@article{"),
            "{plain}"
        );
    }
}
