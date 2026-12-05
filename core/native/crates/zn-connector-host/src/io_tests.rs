//! Tests of the `/api/io/import` and `/api/io/export` routes with a library behind them. Ports of
//! `core/test/io/export-gather.test.ts`, the HTTP and database parts of `io.test.ts` ("import behaviour",
//! "export selection"), and the collection and RDF parts of `formats.test.ts` and `import-fixes.test.ts`.
//!
//! The browser library never reads or writes folders: a request that names a path (`basePath`, `dir`) is
//! refused with 403, so the file and folder cases of the TypeScript tests have no equivalent here
//! (attachment files and the RDF export folder are tested in `zn-ops` and `zn-io`).

use super::*;
use zn_core::db::libraries::{upsert_group_library, GroupInfo};

const BIB: &str = "@article{a, title={Alpha}, author={Smith, Jo}, year={2020}, doi={10.1/ALPHA}}\n@article{b, title={Beta}, author={Smith, Jo}, year={2021}, doi={https://doi.org/10.1/beta}}\n@article{c, title={Gamma}, author={Smith, Jo}, year={2022}}";

const RDF_SAMPLE: &str = include_str!("../tests/data/zotero-sample.rdf");

// ---------------------------------------------------------------------------------------------- helpers

fn library() -> RusqliteBackend {
    RusqliteBackend::open_library(":memory:").unwrap()
}

fn call(db: &RusqliteBackend, method: &str, path: &str, body: Option<&Value>) -> (u16, Value) {
    let mut headers = BTreeMap::new();
    headers.insert("Content-Type".to_owned(), "application/json".to_owned());
    let result = forward_api(
        &mut &*db,
        ApiCall {
            http: method.to_owned(),
            path: path.to_owned(),
            headers,
            body: body.map(|b| serde_json::to_vec(b).unwrap()),
        },
        None,
    );
    let json = serde_json::from_slice(&result.body).unwrap_or(Value::Null);
    (result.status, json)
}

/// `POST /api/io/import` with `text` and the fields of `extra`.
fn do_import(db: &RusqliteBackend, text: &str, extra: Value) -> (u16, Value) {
    let mut body = json!({ "text": text });
    if let Value::Object(fields) = extra {
        for (k, v) in fields {
            body.as_object_mut().unwrap().insert(k, v);
        }
    }
    call(db, "POST", "/api/io/import", Some(&body))
}

/// `POST /api/io/export`.
fn do_export(db: &RusqliteBackend, body: Value) -> (u16, Value) {
    call(db, "POST", "/api/io/export", Some(&body))
}

fn mk(db: &RusqliteBackend, data: Value) -> String {
    let detail = create_item(
        db,
        data.as_object().expect("item data is an object"),
        None,
        CreateItemOptions::default(),
    )
    .unwrap();
    detail
        .data
        .get("key")
        .and_then(Value::as_str)
        .expect("a created item has a key")
        .to_owned()
}

fn mk_collection(db: &RusqliteBackend, name: &str, parent: Option<&str>) -> String {
    create_collection(db, name, parent, None, CreateCollectionOptions::default())
        .unwrap()
        .key
}

fn count(db: &RusqliteBackend, sql: &str) -> i64 {
    db.query_rows(sql, &[]).unwrap()[0].get_i64("n").unwrap()
}

fn collection_name(db: &RusqliteBackend, key: &str) -> String {
    db.query_rows(
        "SELECT name FROM collections WHERE key = ?",
        &[SqlValue::Text(key.to_owned())],
    )
    .unwrap()[0]
        .get_str("name")
        .unwrap()
        .to_owned()
}

/// `(key, parent key)` of the one collection with this name.
fn collection_of(db: &RusqliteBackend, name: &str) -> (String, Option<String>) {
    let rows = db
        .query_rows(
            "SELECT key, parent_key FROM collections WHERE name = ?",
            &[SqlValue::Text(name.to_owned())],
        )
        .unwrap();
    assert_eq!(rows.len(), 1, "collections named {name}");
    (
        rows[0].get_str("key").unwrap().to_owned(),
        rows[0].get_str("parent_key").map(str::to_owned),
    )
}

fn titles_in(db: &RusqliteBackend, collection: &str) -> Vec<String> {
    let mut titles: Vec<String> = db
        .query_rows(
            "SELECT i.title AS title FROM collection_items ci JOIN items i ON i.key = ci.item_key
             WHERE ci.collection_key = ? AND i.deleted = 0",
            &[SqlValue::Text(collection.to_owned())],
        )
        .unwrap()
        .iter()
        .filter_map(|r| r.get_str("title").map(str::to_owned))
        .collect();
    titles.sort();
    titles
}

fn item_data(db: &RusqliteBackend, title: &str) -> Value {
    let rows = db
        .query_rows(
            "SELECT data FROM items WHERE title = ? AND parent_key IS NULL",
            &[SqlValue::Text(title.to_owned())],
        )
        .unwrap();
    assert_eq!(rows.len(), 1, "items titled {title}");
    serde_json::from_str(rows[0].get_str("data").unwrap()).unwrap()
}

fn child_notes(db: &RusqliteBackend, parent: &str) -> Vec<String> {
    db.query_rows(
        "SELECT data FROM items WHERE parent_key = ? AND item_type = 'note'",
        &[SqlValue::Text(parent.to_owned())],
    )
    .unwrap()
    .iter()
    .map(|r| {
        let data: Value = serde_json::from_str(r.get_str("data").unwrap()).unwrap();
        data["note"].as_str().unwrap_or("").to_owned()
    })
    .collect()
}

fn strings(v: &Value) -> Vec<String> {
    v.as_array()
        .expect("an array")
        .iter()
        .map(|s| s.as_str().expect("a string").to_owned())
        .collect()
}

/// `Imported YYYY-MM-DD`
fn is_dated_import_name(name: &str) -> bool {
    let Some(date) = name.strip_prefix("Imported ") else {
        return false;
    };
    let b = date.as_bytes();
    b.len() == 10
        && b.iter().enumerate().all(|(i, c)| {
            if i == 4 || i == 7 {
                *c == b'-'
            } else {
                c.is_ascii_digit()
            }
        })
}

// ------------------------------------------------------------------------------------------ export-gather

/// 40 articles: case-only tag ties, automatic tags, linked URLs, trashed attachments, child notes and three
/// linked files (the fixture of `export-gather.test.ts`). Returns the item keys in creation order.
fn gather_fixture(db: &RusqliteBackend) -> Vec<String> {
    let mut keys = Vec::new();
    for i in 0..40 {
        let tags = if i % 5 == 4 {
            json!([])
        } else {
            // names that differ only by case sort as ties
            json!([
                { "tag": format!("tag{}", i % 4) },
                { "tag": format!("Tag{}", i % 4) },
                { "tag": format!("TAG{}", i % 4) },
                { "tag": format!("auto {i}"), "type": 1 },
                { "tag": "zeta" },
                { "tag": "Alpha" }
            ])
        };
        let key = mk(
            db,
            json!({
                "itemType": "journalArticle",
                "title": format!("Article {i}"),
                "date": format!("{}", 2000 + i),
                "tags": tags
            }),
        );
        if i % 3 != 1 {
            mk(
                db,
                json!({
                    "itemType": "attachment",
                    "linkMode": "linked_url",
                    "parentItem": key,
                    "title": format!("link {i}"),
                    "url": format!("https://example.org/{i}")
                }),
            );
        }
        if i % 4 == 0 {
            mk(
                db,
                json!({
                    "itemType": "attachment",
                    "linkMode": "linked_url",
                    "parentItem": key,
                    "title": format!("second {i}"),
                    "url": format!("https://example.org/{i}/b")
                }),
            );
        }
        if i % 6 == 0 {
            let gone = mk(
                db,
                json!({
                    "itemType": "attachment",
                    "linkMode": "linked_url",
                    "parentItem": key,
                    "title": "trashed",
                    "url": "https://example.org/gone"
                }),
            );
            db.execute(
                "UPDATE items SET deleted = 1 WHERE key = ?",
                &[SqlValue::Text(gone)],
            )
            .unwrap();
        }
        if i % 2 == 0 {
            mk(
                db,
                json!({
                    "itemType": "note",
                    "note": format!("<p>note {i}</p>"),
                    "parentItem": key
                }),
            );
        }
        keys.push(key);
    }
    // three linked files (items that the tests below do not look at)
    db.execute(
        "UPDATE attachments SET path = 'C:/files/a.pdf', link_mode = 'linked_file'
         WHERE item_key IN (SELECT key FROM items WHERE title IN ('link 11', 'link 20', 'link 29'))",
        &[],
    )
    .unwrap();
    keys
}

/// What one query per item gives: the reference of `export-gather.test.ts`.
fn reference(db: &RusqliteBackend, keys: &[String], include_notes: bool) -> Vec<Value> {
    keys.iter()
        .map(|key| {
            let param = || [SqlValue::Text(key.clone())];
            let data_rows = db
                .query_rows("SELECT data FROM items WHERE key = ?", &param())
                .unwrap();
            let data: Value = serde_json::from_str(data_rows[0].get_str("data").unwrap()).unwrap();
            let tag_rows = db
                .query_rows(
                    "SELECT tag, type FROM item_tags WHERE item_key = ? ORDER BY tag COLLATE NOCASE",
                    &param(),
                )
                .unwrap();
            let tags: Vec<String> = tag_rows
                .iter()
                .filter_map(|r| r.get_str("tag").map(str::to_owned))
                .collect();
            let auto_tags: Vec<String> = tag_rows
                .iter()
                .filter(|r| r.get_i64("type") == Some(1))
                .filter_map(|r| r.get_str("tag").map(str::to_owned))
                .collect();
            let note_html: Vec<String> = if include_notes {
                db.query_rows(
                    "SELECT data FROM items WHERE parent_key = ? AND item_type = 'note' AND deleted = 0 ORDER BY date_added, key",
                    &param(),
                )
                .unwrap()
                .iter()
                .filter_map(|r| r.get_str("data"))
                .filter_map(|d| serde_json::from_str::<Value>(d).ok())
                .filter_map(|v| v.get("note").and_then(Value::as_str).map(str::to_owned))
                .filter(|n| !n.is_empty())
                .collect()
            } else {
                Vec::new()
            };
            let notes: Vec<String> = note_html
                .iter()
                .map(|h| zn_core::extract::html::extract_html_text(h, None))
                .filter(|t| !t.is_empty())
                .collect();
            let att_rows = db
                .query_rows(
                    "SELECT a.link_mode, a.path, a.url FROM attachments a JOIN items i ON i.key = a.item_key
                     WHERE i.parent_key = ? AND i.deleted = 0 ORDER BY i.date_added, i.key",
                    &param(),
                )
                .unwrap();
            let files: Vec<String> = att_rows
                .iter()
                .filter(|r| r.get_str("link_mode") != Some("linked_url"))
                .filter_map(|r| r.get_str("path").filter(|p| !p.is_empty()).map(str::to_owned))
                .collect();
            let links: Vec<String> = att_rows
                .iter()
                .filter(|r| r.get_str("link_mode") == Some("linked_url"))
                .filter_map(|r| r.get_str("url").filter(|u| !u.is_empty()).map(str::to_owned))
                .collect();
            json!({
                "data": data,
                "tags": tags,
                "autoTags": auto_tags,
                "notes": notes,
                "noteHtml": note_html,
                "files": files,
                "links": links,
            })
        })
        .collect()
}

fn selected_keys(db: &RusqliteBackend, keys: &[String]) -> Vec<String> {
    select_export_keys(db, Some(keys), None, USER_LIBRARY).unwrap()
}

fn all_keys(db: &RusqliteBackend) -> Vec<String> {
    select_export_keys(db, None, None, USER_LIBRARY).unwrap()
}

#[test]
fn the_whole_library_gives_what_one_query_per_item_gave() {
    let db = library();
    gather_fixture(&db);
    let keys = all_keys(&db);
    assert_eq!(keys.len(), 40);
    for include_notes in [false, true] {
        let got = gather_export_items(&db, &keys, include_notes).unwrap();
        assert_eq!(got.len(), 40);
        assert_eq!(
            got,
            reference(&db, &keys, include_notes),
            "notes {include_notes}"
        );
    }
    // the notes are really there when asked for
    let with_notes = gather_export_items(&db, &keys, true).unwrap();
    assert!(with_notes
        .iter()
        .any(|g| !g["noteHtml"].as_array().unwrap().is_empty()));
    let without = gather_export_items(&db, &keys, false).unwrap();
    assert!(without
        .iter()
        .all(|g| g["noteHtml"].as_array().unwrap().is_empty()));
}

#[test]
fn a_selection_with_repeated_and_unknown_keys_gives_the_same() {
    let db = library();
    let keys = gather_fixture(&db);
    let pick = vec![
        keys[7].clone(),
        keys[0].clone(),
        keys[7].clone(),
        "ZZZZZZZZ".to_owned(),
        keys[39].clone(),
        keys[4].clone(),
    ];
    let selected = selected_keys(&db, &pick);
    assert_eq!(
        selected,
        [
            keys[7].clone(),
            keys[0].clone(),
            keys[39].clone(),
            keys[4].clone()
        ]
    );
    let got = gather_export_items(&db, &selected, true).unwrap();
    let got_keys: Vec<&str> = got
        .iter()
        .map(|g| g["data"]["key"].as_str().unwrap())
        .collect();
    assert_eq!(
        got_keys,
        [
            keys[7].as_str(),
            keys[0].as_str(),
            keys[39].as_str(),
            keys[4].as_str()
        ]
    );
    assert_eq!(got, reference(&db, &selected, true));
}

#[test]
fn nothing_selected_gives_nothing() {
    let db = library();
    gather_fixture(&db);
    let selected = selected_keys(&db, &["ZZZZZZZZ".to_owned()]);
    assert!(selected.is_empty());
    assert!(gather_export_items(&db, &selected, false)
        .unwrap()
        .is_empty());
}

#[test]
fn case_only_tag_ties_automatic_tags_links_and_trashed_attachments_are_all_kept() {
    let db = library();
    let keys = gather_fixture(&db);

    let one = gather_export_items(&db, &[keys[1].clone()], false).unwrap();
    let tags = strings(&one[0]["tags"]);
    let lower: Vec<String> = tags.iter().map(|t| t.to_lowercase()).collect();
    assert_eq!(lower, ["alpha", "auto 1", "tag1", "tag1", "tag1", "zeta"]);
    let mut sorted = tags.clone();
    sorted.sort();
    assert_eq!(sorted, ["Alpha", "TAG1", "Tag1", "auto 1", "tag1", "zeta"]);
    assert_eq!(strings(&one[0]["autoTags"]), ["auto 1"]);
    assert!(strings(&one[0]["links"]).is_empty());

    let two = gather_export_items(&db, &[keys[2].clone()], false).unwrap();
    assert_eq!(strings(&two[0]["links"]), ["https://example.org/2"]);

    // the trashed second attachment is left out
    let six = gather_export_items(&db, &[keys[6].clone()], false).unwrap();
    assert_eq!(strings(&six[0]["links"]), ["https://example.org/6"]);

    // a linked file is a file, not a link
    let eleven = gather_export_items(&db, &[keys[11].clone()], false).unwrap();
    assert_eq!(strings(&eleven[0]["files"]), ["C:/files/a.pdf"]);
    assert!(strings(&eleven[0]["links"]).is_empty());
}

#[test]
fn every_export_format_is_unchanged_and_not_empty() {
    let db = library();
    gather_fixture(&db);
    for format in [
        "bibtex",
        "biblatex",
        "ris",
        "csljson",
        "csv",
        "rdf",
        "mods",
        "betterbibtex",
    ] {
        let (status, first) = do_export(&db, json!({ "format": format, "includeNotes": true }));
        assert_eq!(status, 200, "{format}: {first}");
        let text = first["text"].as_str().unwrap();
        assert!(text.len() > 100, "{format} is too short: {text}");
        assert_eq!(first["count"], 40, "{format}");
        let (_, second) = do_export(&db, json!({ "format": format, "includeNotes": true }));
        assert_eq!(
            first["text"], second["text"],
            "{format} differs between two exports"
        );
    }
}

// ----------------------------------------------------------------------------------- import behaviour

#[test]
fn duplicates_by_doi_are_skipped_including_within_the_file_and_across_imports() {
    let db = library();
    mk(
        &db,
        json!({ "itemType": "journalArticle", "title": "Existing", "DOI": "10.1/alpha" }),
    );
    let text =
        format!("{BIB}\n@article{{d, title={{Beta again}}, year={{2021}}, doi={{10.1/BETA}}}}");
    let (status, r1) = do_import(&db, &text, json!({ "collectionName": "X" }));
    assert_eq!(status, 200, "{r1}");
    assert_eq!(
        (r1["created"].as_i64(), r1["skipped"].as_i64()),
        (Some(2), Some(2))
    );

    let (_, r2) = do_import(&db, BIB, json!({ "collectionName": "Y" }));
    // Gamma has no DOI, so it is imported again
    assert_eq!(
        (r2["created"].as_i64(), r2["skipped"].as_i64()),
        (Some(1), Some(2))
    );
    assert_eq!(
        count(
            &db,
            "SELECT count(*) AS n FROM items WHERE item_type = 'journalArticle'"
        ),
        1 + 2 + 1
    );
}

#[test]
fn default_collection_explicit_collection_and_no_collection() {
    let db = library();
    let (_, r1) = do_import(&db, BIB, json!({ "collectionName": "refs" }));
    assert_eq!(
        collection_name(&db, r1["collectionKey"].as_str().unwrap()),
        "refs"
    );

    let target = mk_collection(&db, "Existing coll", None);
    let (_, r2) = do_import(
        &db,
        "@article{z, title={Zeta}, year={2020}, author={A, B}}",
        json!({ "collectionKey": target }),
    );
    assert_eq!(r2["collectionKey"], target.as_str());
    assert_eq!(titles_in(&db, &target), ["Zeta"]);

    let (_, r3) = do_import(
        &db,
        "@article{y, title={Yota}, year={2020}, author={A, B}}",
        json!({}),
    );
    let dated = collection_name(&db, r3["collectionKey"].as_str().unwrap());
    assert!(is_dated_import_name(&dated), "{dated}");

    let (_, r4) = do_import(
        &db,
        "@article{x, title={Xi}, year={2020}, author={A, B}}",
        json!({ "collectionName": null }),
    );
    assert!(r4["collectionKey"].is_null(), "{r4}");

    let (status, bad) = do_import(&db, BIB, json!({ "collectionKey": "NOPE0000" }));
    assert_eq!(status, 404, "{bad}");
}

#[test]
fn an_empty_import_does_not_create_an_empty_collection() {
    let db = library();
    let before = count(&db, "SELECT count(*) AS n FROM collections");
    let only = "@article{a, title={Only}, doi={10.9/x}, year={2020}}";
    let (_, r) = do_import(&db, only, json!({ "collectionName": "A" }));
    let (_, r2) = do_import(&db, only, json!({ "collectionName": "B" }));
    assert_eq!(r["created"], 1);
    assert_eq!(r2["created"], 0);
    assert_eq!(r2["skipped"], 1);
    assert!(r2["collectionKey"].is_null(), "{r2}");
    assert_eq!(
        count(&db, "SELECT count(*) AS n FROM collections"),
        before + 1
    );
}

#[test]
fn import_errors_are_refused_or_reported() {
    let db = library();
    let (status, body) = do_import(&db, "hello world", json!({}));
    assert_eq!(status, 400, "{body}");
    let (status, body) = do_import(&db, "   ", json!({}));
    assert_eq!(status, 400, "{body}");
    let (status, body) = do_import(&db, "@book{a,title={x}}", json!({ "format": "nope" }));
    assert_eq!(status, 400, "{body}");

    // a broken entry is reported and the good ones still import
    let (status, mixed) = do_import(
        &db,
        "@article{bad, title={Unclosed\n@article{ok, title={Fine}, year={2020}}",
        json!({ "collectionName": null }),
    );
    assert_eq!(status, 200, "{mixed}");
    assert!(mixed["created"].as_i64().unwrap() >= 1, "{mixed}");
    assert!(!mixed["errors"].as_array().unwrap().is_empty(), "{mixed}");
}

#[test]
fn wrong_method_bad_body_and_unknown_route() {
    let db = library();
    let (status, _) = call(&db, "GET", "/api/io/export", None);
    assert_eq!(status, 405);
    let (status, body) = do_export(&db, json!({ "format": "docx" }));
    assert_eq!(status, 400);
    assert!(body["error"]
        .as_str()
        .unwrap()
        .contains("unknown format: docx"));
    let (status, body) = do_export(&db, json!({}));
    assert_eq!(status, 400, "{body}");
    // the browser allowlist refuses a route it does not know (the desktop server answers 404)
    let (status, _) = call(&db, "POST", "/api/io/other", Some(&json!({})));
    assert_eq!(status, 403);
}

#[test]
fn a_request_that_names_a_folder_is_refused() {
    let db = library();
    let (status, body) = do_import(&db, RDF_SAMPLE, json!({ "basePath": "C:/imports" }));
    assert_eq!(status, 403, "{body}");
    assert_eq!(count(&db, "SELECT count(*) AS n FROM items"), 0);
    let (status, body) = do_export(&db, json!({ "format": "rdf", "dir": "C:/out" }));
    assert_eq!(status, 403, "{body}");
}

// ----------------------------------------------------------------------------------- export selection

#[test]
fn export_selection_collection_with_subcollections_notes_and_whole_library() {
    let db = library();
    let root = mk_collection(&db, "Root", None);
    let sub = mk_collection(&db, "Sub", Some(root.as_str()));
    let a = mk(
        &db,
        json!({ "itemType": "book", "title": "In root", "date": "2001", "collections": [root] }),
    );
    mk(
        &db,
        json!({ "itemType": "book", "title": "In sub", "date": "2002", "collections": [sub] }),
    );
    mk(
        &db,
        json!({ "itemType": "book", "title": "Outside", "date": "2003" }),
    );
    mk(
        &db,
        json!({ "itemType": "note", "note": "<p>Child note text</p>", "parentItem": a }),
    );

    let (status, col) = do_export(
        &db,
        json!({ "collectionKey": root, "format": "ris", "includeNotes": true }),
    );
    assert_eq!(status, 200, "{col}");
    assert_eq!(col["filename"], "Root.ris");
    assert_eq!(col["count"], 2);
    let text = col["text"].as_str().unwrap();
    assert!(text.contains("TI  - In root"), "{text}");
    assert!(text.contains("TI  - In sub"), "{text}");
    assert!(!text.contains("Outside"), "{text}");
    assert!(text.contains("N1  - Child note text"), "{text}");

    let (_, no_notes) = do_export(&db, json!({ "collectionKey": root, "format": "ris" }));
    assert!(!no_notes["text"].as_str().unwrap().contains("N1  -"));

    let (_, lib) = do_export(&db, json!({ "format": "bibtex" }));
    assert_eq!(lib["filename"], "My Library.bib");
    assert_eq!(lib["count"], 3);

    let (status, _) = do_export(
        &db,
        json!({ "collectionKey": "NOPE0000", "format": "bibtex" }),
    );
    assert_eq!(status, 404);
}

// ------------------------------------------------------------------------------------------ Zotero RDF

#[test]
fn zotero_rdf_import_files_items_into_the_collection_tree_and_adds_links_only() {
    let db = library();
    let (status, r) = do_import(&db, RDF_SAMPLE, json!({ "collectionName": null }));
    assert_eq!(status, 200, "{r}");
    assert_eq!(r["format"], "rdf");
    assert_eq!(r["created"], 2);
    assert_eq!(r["collections"], 2);
    assert_eq!(r["notes"], 1);
    // the browser never reads a file: the file attachment is reported and the link is kept
    assert_eq!(r["attachments"], 1);
    let errors = strings(&r["errors"]);
    assert_eq!(errors.len(), 1, "{errors:?}");
    assert!(errors[0].contains("import folder"), "{}", errors[0]);

    let article = item_data(&db, "Outcomes after liver transplantation");
    assert_eq!(article["itemType"], "journalArticle");
    assert_eq!(article["publicationTitle"], "The Lancet");
    assert_eq!(article["DOI"], "10.1016/s0140-6736(23)00001-1");
    assert_eq!(article["extra"], "Citation Key: smith2023outcomes");
    let tags: Vec<String> = article["tags"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| {
            format!(
                "{}|{}",
                t["tag"].as_str().unwrap(),
                t["type"].as_i64().unwrap_or(0)
            )
        })
        .collect();
    assert_eq!(tags, ["transplant|0", "liver|1"]);
    let key = article["key"].as_str().unwrap();
    assert_eq!(child_notes(&db, key), ["<p>Remember this</p>"]);
    let links = db
        .query_rows(
            "SELECT a.link_mode, a.url FROM attachments a JOIN items i ON i.key = a.item_key WHERE i.parent_key = ?",
            &[SqlValue::Text(key.to_owned())],
        )
        .unwrap();
    assert_eq!(links.len(), 1);
    assert_eq!(links[0].get_str("link_mode"), Some("linked_url"));
    assert_eq!(
        links[0].get_str("url"),
        Some("https://example.org/supplement")
    );

    let (root, root_parent) = collection_of(&db, "Imported");
    let (sub, sub_parent) = collection_of(&db, "Trials");
    assert_eq!(root_parent, None);
    assert_eq!(sub_parent.as_deref(), Some(root.as_str()));
    assert_eq!(titles_in(&db, &sub), ["Surgical Anatomy"]);
    assert_eq!(
        titles_in(&db, &root),
        ["Outcomes after liver transplantation"]
    );
    assert_eq!(r["collectionKey"], root.as_str());
}

#[test]
fn rdf_export_and_reimport_keeps_the_item_collection_and_note() {
    let src = library();
    let papers = mk_collection(&src, "Papers", None);
    let item = mk(
        &src,
        json!({
            "itemType": "journalArticle",
            "title": "Alpha study",
            "creators": [{ "creatorType": "author", "firstName": "Jane", "lastName": "Smith" }],
            "publicationTitle": "The Lancet",
            "journalAbbreviation": "Lancet",
            "volume": "383",
            "issue": "9",
            "pages": "100–110",
            "date": "2023-11-02",
            "DOI": "10.1016/s0140-6736(23)00001-1",
            "ISSN": "0140-6736",
            "abstractNote": "An abstract",
            "tags": [{ "tag": "transplant" }],
            "collections": [papers]
        }),
    );
    mk(
        &src,
        json!({ "itemType": "note", "note": "<p>Child note</p>", "parentItem": item }),
    );
    let (status, exported) = do_export(
        &src,
        json!({ "collectionKey": papers, "format": "rdf", "includeNotes": true }),
    );
    assert_eq!(status, 200, "{exported}");
    assert_eq!(exported["filename"], "Papers.rdf");
    let text = exported["text"].as_str().unwrap();
    assert!(
        text.contains("<z:itemType>journalArticle</z:itemType>"),
        "{text}"
    );
    assert!(
        text.contains("<foaf:surname>Smith</foaf:surname>"),
        "{text}"
    );
    assert!(
        text.contains("<dc:identifier>DOI 10.1016/s0140-6736(23)00001-1</dc:identifier>"),
        "{text}"
    );
    assert!(text.contains("<z:Collection"), "{text}");

    let dst = library();
    let (status, r) = do_import(&dst, text, json!({}));
    assert_eq!(status, 200, "{r}");
    assert_eq!(r["errors"], json!([]));
    assert_eq!(r["created"], 1);
    let back = item_data(&dst, "Alpha study");
    assert_eq!(back["itemType"], "journalArticle");
    assert_eq!(back["publicationTitle"], "The Lancet");
    assert_eq!(back["journalAbbreviation"], "Lancet");
    assert_eq!(back["volume"], "383");
    assert_eq!(back["issue"], "9");
    assert_eq!(back["pages"], "100–110");
    assert_eq!(back["date"], "2023-11-02");
    assert_eq!(back["ISSN"], "0140-6736");
    assert_eq!(back["abstractNote"], "An abstract");
    assert_eq!(back["creators"][0]["lastName"], "Smith");
    assert_eq!(back["tags"][0]["tag"], "transplant");
    assert_eq!(
        child_notes(&dst, back["key"].as_str().unwrap()),
        ["<p>Child note</p>"]
    );
    let names: Vec<String> = dst
        .query_rows("SELECT name FROM collections", &[])
        .unwrap()
        .iter()
        .map(|r| r.get_str("name").unwrap().to_owned())
        .collect();
    assert_eq!(names, ["Papers"]);
}

#[test]
fn rdf_export_writes_the_linked_urls_of_an_item() {
    let db = library();
    let item = mk(
        &db,
        json!({ "itemType": "book", "title": "With links", "date": "2020" }),
    );
    mk(
        &db,
        json!({
            "itemType": "attachment", "linkMode": "linked_url", "parentItem": item,
            "title": "Supplement", "url": "https://example.org/supplement"
        }),
    );
    let (status, exported) = do_export(&db, json!({ "keys": [item], "format": "rdf" }));
    assert_eq!(status, 200, "{exported}");
    let text = exported["text"].as_str().unwrap();
    assert!(
        text.contains("<link:link rdf:resource=\"https://example.org/supplement\"/>"),
        "{text}"
    );
}

#[test]
fn mods_export_filename_and_reimport() {
    let src = library();
    let item = mk(
        &src,
        json!({
            "itemType": "journalArticle",
            "title": "The spleen",
            "creators": [
                { "creatorType": "author", "firstName": "Ann", "lastName": "Lee" },
                { "creatorType": "editor", "firstName": "Bo", "lastName": "Kim" }
            ],
            "publicationTitle": "Textbook of Surgery",
            "volume": "4",
            "date": "2020-05",
            "DOI": "10.5555/spleen.1",
            "tags": [{ "tag": "anatomy" }]
        }),
    );
    let (status, exported) = do_export(
        &src,
        json!({ "keys": [item], "format": "mods", "includeNotes": true }),
    );
    assert_eq!(status, 200, "{exported}");
    assert_eq!(exported["filename"], "Exported Items.xml");
    let text = exported["text"].as_str().unwrap();
    assert!(
        text.contains("<genre authority=\"local\">journalArticle</genre>"),
        "{text}"
    );

    let dst = library();
    let (status, r) = do_import(&dst, text, json!({}));
    assert_eq!(status, 200, "{r}");
    assert_eq!(r["format"], "mods");
    assert_eq!(r["errors"], json!([]));
    let back = item_data(&dst, "The spleen");
    assert_eq!(back["publicationTitle"], "Textbook of Surgery");
    assert_eq!(back["volume"], "4");
    assert_eq!(back["date"], "2020-05");
    assert_eq!(back["DOI"], "10.5555/spleen.1");
    assert_eq!(back["creators"][1]["creatorType"], "editor");
    assert_eq!(back["tags"][0]["tag"], "anatomy");
}

// ------------------------------------------------------------------------------------------ import fixes

#[test]
fn every_item_of_a_new_nested_collection_lands_in_the_deepest_collection() {
    let src = library();
    let top = mk_collection(&src, "Top", None);
    let mid = mk_collection(&src, "Mid", Some(top.as_str()));
    let leaf = mk_collection(&src, "Leaf", Some(mid.as_str()));
    mk(
        &src,
        json!({ "itemType": "book", "title": "A", "collections": [leaf] }),
    );
    mk(
        &src,
        json!({ "itemType": "book", "title": "B", "collections": [leaf] }),
    );
    let (status, exported) = do_export(&src, json!({ "format": "rdf" }));
    assert_eq!(status, 200, "{exported}");

    let dst = library();
    let (status, r) = do_import(
        &dst,
        exported["text"].as_str().unwrap(),
        json!({ "collectionName": null }),
    );
    assert_eq!(status, 200, "{r}");
    assert_eq!(r["errors"], json!([]));
    assert_eq!(r["created"], 2);
    let (leaf_key, leaf_parent) = collection_of(&dst, "Leaf");
    let (mid_key, mid_parent) = collection_of(&dst, "Mid");
    let (top_key, top_parent) = collection_of(&dst, "Top");
    assert_eq!(top_parent, None);
    assert_eq!(mid_parent.as_deref(), Some(top_key.as_str()));
    assert_eq!(leaf_parent.as_deref(), Some(mid_key.as_str()));
    assert_eq!(titles_in(&dst, &leaf_key), ["A", "B"]);
    assert!(titles_in(&dst, &top_key).is_empty());
    assert!(titles_in(&dst, &mid_key).is_empty());
}

const FILED_THEN_LOOSE: &str = r##"<?xml version="1.0" encoding="utf-8"?>
<rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#" xmlns:bib="http://purl.org/net/biblio#"
         xmlns:dc="http://purl.org/dc/elements/1.1/" xmlns:dcterms="http://purl.org/dc/terms/"
         xmlns:z="http://www.zotero.org/namespaces/export#">
  <bib:Book rdf:about="#item_1"><z:itemType>book</z:itemType><dc:title>Filed</dc:title></bib:Book>
  <bib:Book rdf:about="#item_2"><z:itemType>book</z:itemType><dc:title>Loose</dc:title></bib:Book>
  <z:Collection rdf:about="#collection_1"><dc:title>Only</dc:title><dcterms:hasPart rdf:resource="#item_1"/></z:Collection>
</rdf:RDF>"##;

#[test]
fn items_without_a_collection_are_not_filed_under_the_first_items_collection() {
    let dst = library();
    let (status, r) = do_import(&dst, FILED_THEN_LOOSE, json!({ "collectionName": null }));
    assert_eq!(status, 200, "{r}");
    assert_eq!(r["errors"], json!([]));
    let (only, _) = collection_of(&dst, "Only");
    assert_eq!(titles_in(&dst, &only), ["Filed"]);
    assert_eq!(r["collectionKey"], only.as_str());
    // the loose item stays unfiled
    let filed: Vec<String> = db_titles_in_no_collection(&dst);
    assert_eq!(filed, ["Loose"]);

    // with the default "import into a new collection", the loose item goes there instead
    let dst2 = library();
    let (status, r2) = do_import(&dst2, FILED_THEN_LOOSE, json!({}));
    assert_eq!(status, 200, "{r2}");
    assert_eq!(r2["errors"], json!([]));
    let (only2, _) = collection_of(&dst2, "Only");
    assert_eq!(titles_in(&dst2, &only2), ["Filed"]);
    let imported = dst2
        .query_rows(
            "SELECT key, name FROM collections WHERE name LIKE 'Imported %'",
            &[],
        )
        .unwrap();
    assert_eq!(imported.len(), 1);
    assert_eq!(
        titles_in(&dst2, imported[0].get_str("key").unwrap()),
        ["Loose"]
    );
}

/// Titles of the top-level items that are in no collection.
fn db_titles_in_no_collection(db: &RusqliteBackend) -> Vec<String> {
    db.query_rows(
        "SELECT title FROM items WHERE parent_key IS NULL AND key NOT IN (SELECT item_key FROM collection_items)",
        &[],
    )
    .unwrap()
    .iter()
    .map(|r| r.get_str("title").unwrap().to_owned())
    .collect()
}

#[test]
fn two_articles_of_one_journal_keep_their_own_volume_and_issue_through_the_library() {
    let src = library();
    for (title, volume, issue) in [("First", "1", "2"), ("Second", "9", "7")] {
        mk(
            &src,
            json!({
                "itemType": "journalArticle",
                "title": title,
                "publicationTitle": "The Lancet",
                "journalAbbreviation": "Lancet",
                "ISSN": "0140-6736",
                "volume": volume,
                "issue": issue
            }),
        );
    }
    let (status, exported) = do_export(&src, json!({ "format": "rdf" }));
    assert_eq!(status, 200, "{exported}");
    let text = exported["text"].as_str().unwrap();
    assert_eq!(
        text.matches("rdf:about=\"urn:issn:0140-6736\"").count(),
        1,
        "{text}"
    );
    assert_eq!(text.matches("<prism:volume>").count(), 2, "{text}");

    let dst = library();
    let (_, r) = do_import(&dst, text, json!({ "collectionName": null }));
    assert_eq!(r["errors"], json!([]));
    for (title, volume, issue) in [("First", "1", "2"), ("Second", "9", "7")] {
        let d = item_data(&dst, title);
        assert_eq!(
            [
                d["volume"].as_str().unwrap(),
                d["issue"].as_str().unwrap(),
                d["publicationTitle"].as_str().unwrap(),
                d["journalAbbreviation"].as_str().unwrap(),
                d["ISSN"].as_str().unwrap()
            ],
            [volume, issue, "The Lancet", "Lancet", "0140-6736"],
            "{title}"
        );
    }
}

#[test]
fn a_collection_that_contains_its_own_ancestor_does_not_overflow_the_stack() {
    let rdf = r##"<?xml version="1.0" encoding="utf-8"?>
<rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#" xmlns:bib="http://purl.org/net/biblio#"
         xmlns:dc="http://purl.org/dc/elements/1.1/" xmlns:dcterms="http://purl.org/dc/terms/"
         xmlns:z="http://www.zotero.org/namespaces/export#">
  <bib:Book rdf:about="#item_1"><z:itemType>book</z:itemType><dc:title>In B</dc:title></bib:Book>
  <z:Collection rdf:about="#c_r"><dc:title>R</dc:title><dcterms:hasPart rdf:resource="#c_a"/></z:Collection>
  <z:Collection rdf:about="#c_a"><dc:title>A</dc:title><dcterms:hasPart rdf:resource="#c_b"/></z:Collection>
  <z:Collection rdf:about="#c_b"><dc:title>B</dc:title><dcterms:hasPart rdf:resource="#c_a"/><dcterms:hasPart rdf:resource="#c_b"/><dcterms:hasPart rdf:resource="#item_1"/></z:Collection>
</rdf:RDF>"##;
    let db = library();
    let (status, r) = do_import(&db, rdf, json!({ "collectionName": null }));
    assert_eq!(status, 200, "{r}");
    assert_eq!(r["errors"], json!([]));
    let (b, b_parent) = collection_of(&db, "B");
    let (a, a_parent) = collection_of(&db, "A");
    let (r_key, _) = collection_of(&db, "R");
    assert_eq!(titles_in(&db, &b), ["In B"]);
    assert_eq!(a_parent.as_deref(), Some(r_key.as_str()));
    assert_eq!(b_parent.as_deref(), Some(a.as_str()));
}

#[test]
fn collections_of_a_group_library_are_not_written_into_my_librarys_export() {
    let db = library();
    let g = upsert_group_library(
        &db,
        &GroupInfo {
            group_id: 500,
            name: "Group".to_owned(),
            editable: true,
            files_editable: true,
            version: 1,
        },
    )
    .unwrap();
    mk_collection(&db, "Mine", None);
    create_collection(
        &db,
        "Theirs",
        None,
        Some(g.id),
        CreateCollectionOptions::default(),
    )
    .unwrap();
    mk(&db, json!({ "itemType": "book", "title": "In my library" }));

    let (status, mine) = do_export(&db, json!({ "format": "rdf" }));
    assert_eq!(status, 200, "{mine}");
    let mine = mine["text"].as_str().unwrap();
    assert!(mine.contains("<dc:title>Mine</dc:title>"), "{mine}");
    assert!(!mine.contains("Theirs"), "{mine}");

    let (status, theirs) = do_export(&db, json!({ "format": "rdf", "library": g.id }));
    assert_eq!(status, 200, "{theirs}");
    let theirs = theirs["text"].as_str().unwrap();
    assert!(theirs.contains("<dc:title>Theirs</dc:title>"), "{theirs}");
    assert!(!theirs.contains("<dc:title>Mine</dc:title>"), "{theirs}");
}
