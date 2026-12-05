//! HTTP-level ports of the saved-search, quick-search, duplicate, maintenance and reference-API tests
//! (`core/test/searches/search.test.ts`, `core/test/duplicates/duplicates.test.ts`,
//! `core/test/maintenance/maintenance.test.ts`, `core/test/references/references.test.ts`): status codes and
//! response bodies of the routes the browser library calls, through `forward_api`.
//! In-memory libraries only; no network (the reference routes use the disabled HTTP backend).

use std::collections::BTreeMap;

use serde_json::{json, Value};
use zn_connector_host::api::{forward_api, ApiCall};
use zn_core::db::keys::derive_columns;
use zn_core::db::rusqlite_backend::RusqliteBackend;
use zn_core::traits::{SqlBackend, SqlValue};

fn call(db: &RusqliteBackend, method: &str, path: &str, body: Option<Value>) -> (u16, Value) {
    let mut headers = BTreeMap::new();
    let bytes = body.as_ref().map(|b| serde_json::to_vec(b).unwrap());
    if bytes.is_some() {
        headers.insert("Content-Type".to_owned(), "application/json".to_owned());
    }
    let res = forward_api(
        &mut &*db,
        ApiCall {
            http: method.to_owned(),
            path: path.to_owned(),
            headers,
            body: bytes,
        },
        None,
    );
    let json = serde_json::from_slice(&res.body).unwrap_or(Value::Null);
    (res.status, json)
}

fn cond(field: &str, operator: &str, value: &str) -> Value {
    json!({ "field": field, "operator": operator, "value": value })
}

/// Item keys of a list response, in the order the server returned them.
fn keys_in_order(list: &Value) -> Vec<String> {
    list["items"]
        .as_array()
        .unwrap_or_else(|| panic!("no items in {list}"))
        .iter()
        .map(|i| i["key"].as_str().unwrap().to_owned())
        .collect()
}

fn sorted_keys(list: &Value) -> Vec<String> {
    let mut k = keys_in_order(list);
    k.sort();
    k
}

/// `K(1, 2)` of the TS tests: `AAAAAAA1`, `BBBBBBB2`, ...
fn k(nums: &[u8]) -> Vec<String> {
    let mut out: Vec<String> = nums
        .iter()
        .map(|&x| {
            let ch = (b'A' + x - 1) as char;
            format!("{}{x}", ch.to_string().repeat(7))
        })
        .collect();
    out.sort();
    out
}

fn add_item(db: &RusqliteBackend, mut data: Value, parent: Option<&str>, deleted: i64) {
    let (key, item_type, added, cols, tags) = {
        let obj = data.as_object_mut().unwrap();
        let key = obj["key"].as_str().unwrap().to_owned();
        let item_type = obj["itemType"].as_str().unwrap().to_owned();
        let added = obj
            .get("dateAdded")
            .and_then(Value::as_str)
            .unwrap_or("2024-01-01T00:00:00Z")
            .to_owned();
        obj.insert("dateAdded".to_owned(), json!(added));
        obj.insert("dateModified".to_owned(), json!(added));
        let tags: Vec<String> = obj
            .get("tags")
            .and_then(Value::as_array)
            .map(|a| {
                a.iter()
                    .filter_map(|t| t.get("tag").and_then(Value::as_str).map(str::to_owned))
                    .collect()
            })
            .unwrap_or_default();
        let cols = derive_columns(obj);
        (key, item_type, added, cols, tags)
    };
    db.execute(
        "INSERT INTO items(key, item_type, parent_key, title, creators_summary, year, publication, data, date_added, date_modified, deleted)
         VALUES(?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
        &[
            SqlValue::Text(key.clone()),
            SqlValue::Text(item_type),
            parent
                .map(|p| SqlValue::Text(p.to_owned()))
                .unwrap_or(SqlValue::Null),
            SqlValue::Text(cols.title),
            SqlValue::Text(cols.creators_summary),
            cols.year.map(SqlValue::Integer).unwrap_or(SqlValue::Null),
            cols.publication.map(SqlValue::Text).unwrap_or(SqlValue::Null),
            SqlValue::Text(data.to_string()),
            SqlValue::Text(added.clone()),
            SqlValue::Text(added),
            SqlValue::Integer(deleted),
        ],
    )
    .unwrap();
    for tag in tags {
        db.execute(
            "INSERT INTO item_tags(item_key, tag, type) VALUES(?, ?, 0)",
            &[SqlValue::Text(key.clone()), SqlValue::Text(tag)],
        )
        .unwrap();
    }
}

fn add_attachment(db: &RusqliteBackend, key: &str, parent: &str, content_type: &str) {
    add_item(
        db,
        json!({
            "key": key,
            "itemType": "attachment",
            "title": format!("att {key}"),
            "contentType": content_type,
            "linkMode": "imported_file",
            "parentItem": parent,
        }),
        Some(parent),
        0,
    );
    db.execute(
        "INSERT INTO attachments(item_key, link_mode, content_type, path) VALUES(?, 'imported_file', ?, NULL)",
        &[
            SqlValue::Text(key.to_owned()),
            SqlValue::Text(content_type.to_owned()),
        ],
    )
    .unwrap();
}

/// The 11-row library of `core/test/searches/search.test.ts`.
fn search_library() -> RusqliteBackend {
    let db = RusqliteBackend::open_library(":memory:").unwrap();
    add_item(
        &db,
        json!({
            "key": "AAAAAAA1",
            "itemType": "journalArticle",
            "title": "Deep learning for radiology",
            "creators": [
                { "creatorType": "author", "firstName": "Ann", "lastName": "Smith" },
                { "creatorType": "author", "firstName": "Bob", "lastName": "Jones" },
            ],
            "date": "2020-05-01",
            "abstractNote": "We study neural networks applied to chest imaging.",
            "publicationTitle": "Journal of Medical AI",
            "tags": [{ "tag": "ml" }, { "tag": "imaging" }],
            "dateAdded": "2024-03-01T00:00:00Z",
        }),
        None,
        0,
    );
    add_item(
        &db,
        json!({
            "key": "NOTE0001",
            "itemType": "note",
            "note": "<p>Great <b>transformer</b> paper</p>",
            "parentItem": "AAAAAAA1",
        }),
        Some("AAAAAAA1"),
        0,
    );
    add_attachment(&db, "ATT00001", "AAAAAAA1", "text/html");
    add_attachment(&db, "ATT00002", "AAAAAAA1", "application/pdf");
    db.execute(
        "INSERT INTO fulltext(attachment_key, content, source, indexed_at) VALUES('ATT00002', ?, 'zotero-cache', '2024-01-01T00:00:00Z')",
        &[SqlValue::Text(
            "convolutional segmentation of pulmonary nodules in lung scans".to_owned(),
        )],
    )
    .unwrap();
    add_item(
        &db,
        json!({
            "key": "BBBBBBB2",
            "itemType": "book",
            "title": "Surgical anatomy",
            "creators": [{ "creatorType": "author", "firstName": "Cara", "lastName": "Brown" }],
            "date": "2018",
            "tags": [{ "tag": "imaging" }],
            "dateAdded": "2024-02-01T00:00:00Z",
        }),
        None,
        0,
    );
    add_item(
        &db,
        json!({
            "key": "CCCCCCC3",
            "itemType": "journalArticle",
            "title": "Trashed article about zebras",
            "dateAdded": "2024-01-15T00:00:00Z",
        }),
        None,
        1,
    );
    add_item(
        &db,
        json!({
            "key": "DDDDDDD4",
            "itemType": "journalArticle",
            "title": "Zebra genetics",
            "creators": [
                { "creatorType": "author", "lastName": "Lee" },
                { "creatorType": "author", "lastName": "Kim" },
            ],
            "date": "March 2022",
            "dateAdded": "2024-04-01T00:00:00Z",
        }),
        None,
        0,
    );
    add_item(
        &db,
        json!({
            "key": "EEEEEEE5",
            "itemType": "conferencePaper",
            "title": "Paper on kidneys",
            "proceedingsTitle": "Kidney Congress",
            "DOI": "10.1/xyz",
            "date": "2021-11-15",
            "dateAdded": "2025-06-01T00:00:00Z",
        }),
        None,
        0,
    );
    add_item(
        &db,
        json!({
            "key": "FFFFFFF6",
            "itemType": "note",
            "note": "<p>standalone zebra note</p>",
            "dateAdded": "2023-06-01T00:00:00Z",
        }),
        None,
        0,
    );
    add_item(
        &db,
        json!({
            "key": "GGGGGGG7",
            "itemType": "journalArticle",
            "title": "Obscure findings",
            "date": "2019",
            "dateAdded": "2023-01-01T00:00:00Z",
        }),
        None,
        0,
    );
    add_item(
        &db,
        json!({
            "key": "NOTE0002",
            "itemType": "note",
            "note": "<p>rare keyword quokka</p>",
            "parentItem": "GGGGGGG7",
        }),
        Some("GGGGGGG7"),
        0,
    );
    db.execute(
        "INSERT INTO collections(key, name) VALUES('COLLAAA1', 'Radiology')",
        &[],
    )
    .unwrap();
    db.execute(
        "INSERT INTO collections(key, name, parent_key) VALUES('COLLAAA2', 'Sub', 'COLLAAA1')",
        &[],
    )
    .unwrap();
    db.execute(
        "INSERT INTO collection_items VALUES('COLLAAA1', 'AAAAAAA1')",
        &[],
    )
    .unwrap();
    db.execute(
        "INSERT INTO collection_items VALUES('COLLAAA2', 'BBBBBBB2')",
        &[],
    )
    .unwrap();
    zn_core::search::fts::rebuild_search_index(&db).unwrap();
    zn_core::migrations::rebuild_quick_index(&db).unwrap();
    zn_core::migrations::rebuild_quick_all(&db).unwrap();
    zn_core::migrations::rebuild_tag_trigram(&db).unwrap();
    db
}

fn row_tags(db: &RusqliteBackend, key: &str) -> Vec<String> {
    db.query_rows(
        "SELECT tag FROM item_tags WHERE item_key = ? ORDER BY tag",
        &[SqlValue::Text(key.to_owned())],
    )
    .unwrap()
    .into_iter()
    .map(|r| r.get_str("tag").unwrap().to_owned())
    .collect()
}

// ------------------------------------------------------------------------------------------
// searches
// ------------------------------------------------------------------------------------------

#[test]
fn saved_search_crud_over_http() {
    let db = search_library();
    let (status, created) = call(
        &db,
        "POST",
        "/api/searches",
        Some(json!({
            "name": "  Imaging  ",
            "conditions": [cond("tag", "is", "imaging")],
            "options": { "match": "all" },
        })),
    );
    assert_eq!(status, 201, "{created}");
    let key = created["key"].as_str().unwrap().to_owned();
    assert_eq!(key.len(), 8);
    assert!(
        key.bytes()
            .all(|b| b.is_ascii_digit() || b.is_ascii_uppercase()),
        "{key}"
    );
    assert_eq!(created["name"], "Imaging");
    assert_eq!(created["options"]["match"], "all");

    let (status, list) = call(&db, "GET", "/api/searches", None);
    assert_eq!(status, 200);
    assert!(list
        .as_array()
        .unwrap()
        .iter()
        .any(|s| s["key"] == json!(key)));

    let (status, one) = call(&db, "GET", &format!("/api/searches/{key}"), None);
    assert_eq!(status, 200);
    assert_eq!(one["conditions"], json!([cond("tag", "is", "imaging")]));

    let (_, renamed) = call(
        &db,
        "PATCH",
        &format!("/api/searches/{key}"),
        Some(json!({ "name": "Imaging 2" })),
    );
    assert_eq!(renamed["name"], "Imaging 2");
    let (_, patched) = call(
        &db,
        "PATCH",
        &format!("/api/searches/{key}"),
        Some(json!({
            "conditions": [cond("year", "is", "2018")],
            "options": { "includeTrash": true },
        })),
    );
    assert_eq!(patched["conditions"][0]["field"], "year");
    assert_eq!(patched["options"]["includeTrash"], true);
    assert_eq!(patched["name"], "Imaging 2");

    let (status, items) = call(&db, "GET", &format!("/api/items?search={key}"), None);
    assert_eq!(status, 200, "{items}");
    assert_eq!(keys_in_order(&items), vec!["BBBBBBB2"]);

    let (status, _) = call(&db, "DELETE", &format!("/api/searches/{key}"), None);
    assert_eq!(status, 200);
    assert_eq!(
        call(&db, "GET", &format!("/api/searches/{key}"), None).0,
        404
    );
    assert_eq!(
        call(&db, "DELETE", &format!("/api/searches/{key}"), None).0,
        404
    );
    assert_eq!(
        call(&db, "GET", &format!("/api/items?search={key}"), None).0,
        404
    );
}

#[test]
fn saved_search_validation_answers_400_404_and_405() {
    let db = search_library();
    let bad_bodies = [
        json!({ "name": "", "conditions": [cond("tag", "is", "x")] }),
        json!({ "name": "x", "conditions": [] }),
        json!({ "name": "x", "conditions": [cond("tag", "is", "")] }),
        json!({ "name": "x", "conditions": [cond("nope", "is", "x")] }),
        json!({ "name": "x", "conditions": [cond("date", "is", "garbage")] }),
        json!({ "name": "x", "conditions": [cond("tag", "is", "x")], "options": { "match": "some" } }),
        json!({ "name": "x", "conditions": "tag" }),
    ];
    for body in bad_bodies {
        let (status, res) = call(&db, "POST", "/api/searches", Some(body.clone()));
        assert_eq!(status, 400, "body {body}: {res}");
    }
    assert_eq!(
        call(
            &db,
            "PATCH",
            "/api/searches/NOSUCHKY",
            Some(json!({ "name": "n" }))
        )
        .0,
        404
    );
    assert_eq!(call(&db, "PUT", "/api/searches", Some(json!({}))).0, 405);
    assert_eq!(call(&db, "GET", "/api/searches/run", None).0, 405);
    assert_eq!(call(&db, "DELETE", "/api/searches", None).0, 405);
}

#[test]
fn searches_run_sorts_pages_and_includes_tags() {
    let db = search_library();
    let (status, body) = call(
        &db,
        "POST",
        "/api/searches/run",
        Some(json!({
            "conditions": [cond("year", "isAfter", "2000")],
            "options": { "match": "all" },
            "sort": "year",
            "dir": "asc",
            "limit": 2,
            "offset": 1,
            "include": ["tags"],
        })),
    );
    assert_eq!(status, 200, "{body}");
    // A1 B2 D4 E5 G7 have a year (the standalone note has none)
    assert_eq!(body["total"], 5);
    // 2018, 2019, 2020, ...: skipping the first leaves 2019 and 2020
    assert_eq!(keys_in_order(&body), vec!["GGGGGGG7", "AAAAAAA1"]);
    let mut tags: Vec<String> = body["items"][1]["tags"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["tag"].as_str().unwrap().to_owned())
        .collect();
    tags.sort();
    assert_eq!(tags, vec!["imaging", "ml"]);
}

#[test]
fn list_items_with_a_saved_search_pages_sorts_and_combines_with_other_filters() {
    let db = search_library();
    let (_, saved) = call(
        &db,
        "POST",
        "/api/searches",
        Some(json!({ "name": "All years", "conditions": [cond("year", "isAfter", "1900")] })),
    );
    let key = saved["key"].as_str().unwrap().to_owned();
    let list = |extra: &str| -> Value {
        let (status, body) = call(
            &db,
            "GET",
            &format!("/api/items?search={key}&{extra}"),
            None,
        );
        assert_eq!(status, 200, "{extra}: {body}");
        body
    };

    let all = list("sort=title&dir=asc&limit=100");
    let all_keys = keys_in_order(&all);
    assert_eq!(all["total"], json!(all_keys.len()));
    assert_eq!(all_keys.len(), 5);
    let titles: Vec<String> = all["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|i| i["title"].as_str().unwrap().to_lowercase())
        .collect();
    let mut sorted_titles = titles.clone();
    sorted_titles.sort();
    assert_eq!(titles, sorted_titles, "title order, A to Z");

    let p1 = list("sort=title&dir=asc&limit=2&offset=0");
    let p2 = list("sort=title&dir=asc&limit=2&offset=2");
    assert_eq!(p1["total"], all["total"]);
    let mut paged = keys_in_order(&p1);
    paged.extend(keys_in_order(&p2));
    assert_eq!(paged, all_keys[..4].to_vec());

    let desc = list("sort=year&dir=desc&limit=100");
    let years: Vec<i64> = desc["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|i| i["year"].as_i64().unwrap())
        .collect();
    let mut expected = years.clone();
    expected.sort_by(|a, b| b.cmp(a));
    assert_eq!(years, expected, "year order, newest first");

    // combined with the other list filters
    assert_eq!(
        sorted_keys(&list("tag=imaging&sort=title&limit=100")),
        k(&[1, 2])
    );
    assert_eq!(keys_in_order(&list("q=anatomy&limit=100")), k(&[2]));
    assert_eq!(list("collection=COLLAAA1&limit=100")["total"], 1);
}

#[test]
fn quick_search_modes_over_http() {
    let db = search_library();
    let q = |text: &str, qmode: Option<&str>| -> (u16, Vec<String>) {
        let mut path = format!("/api/items?q={}&limit=100", text.replace(' ', "+"));
        if let Some(m) = qmode {
            path.push_str(&format!("&qmode={m}"));
        }
        let (status, body) = call(&db, "GET", &path, None);
        let keys = if status == 200 {
            sorted_keys(&body)
        } else {
            Vec::new()
        };
        (status, keys)
    };
    assert_eq!(q("smith", None).1, k(&[1]));
    assert!(
        q("ml", None).1.is_empty(),
        "default mode: title, creator and year only"
    );
    assert!(q("ml", Some("titleCreatorYear")).1.is_empty());
    assert_eq!(q("ml", Some("fields")).1, k(&[1]));
    assert_eq!(q("chest imaging", Some("fields")).1, k(&[1]));
    assert_eq!(
        q("kidney 10.1", Some("fields")).1,
        k(&[5]),
        "every word, any field"
    );
    assert!(q("pulmonary", Some("fields")).1.is_empty());
    assert_eq!(q("pulmonary", Some("everything")).1, k(&[1]), "full text");
    assert_eq!(q("quokka", Some("everything")).1, k(&[7]), "child note");
    assert_eq!(q("transformer smith", Some("everything")).1, k(&[1]));
    assert_eq!(q("2018", Some("titleCreatorYear")).1, k(&[2]));
    assert_eq!(q("x", Some("bogus")).0, 400, "an unknown qmode is refused");

    let (status, body) = call(&db, "GET", "/api/items?q=pulmonary&qmode=everything", None);
    assert_eq!(status, 200);
    assert_eq!(body["total"], 1);
}

// ------------------------------------------------------------------------------------------
// duplicates
// ------------------------------------------------------------------------------------------

#[test]
fn duplicates_routes_list_describe_and_remember_not_duplicates() {
    let db = RusqliteBackend::open_library(":memory:").unwrap();
    for (key, added) in [
        ("EXCL0001", "2024-01-01T00:00:00Z"),
        ("EXCL0002", "2024-02-01T00:00:00Z"),
    ] {
        add_item(
            &db,
            json!({
                "key": key,
                "itemType": "journalArticle",
                "title": "Duplicate Paper",
                "DOI": "10.1000/dup1",
                "dateAdded": added,
            }),
            None,
            0,
        );
    }
    let (status, list) = call(&db, "GET", "/api/duplicates", None);
    assert_eq!(status, 200, "{list}");
    assert_eq!(list["total"], 1);
    assert_eq!(list["sets"][0]["keys"], json!(["EXCL0001", "EXCL0002"]));
    assert_eq!(list["sets"][0]["reason"], "doi");

    let (status, set) = call(
        &db,
        "GET",
        "/api/duplicates/set?keys=EXCL0001,EXCL0002",
        None,
    );
    assert_eq!(status, 200, "{set}");
    assert_eq!(
        set["defaultMasterKey"], "EXCL0001",
        "the older item is the default master"
    );
    assert_eq!(set["items"].as_array().unwrap().len(), 2);

    assert_eq!(call(&db, "POST", "/api/duplicates", Some(json!({}))).0, 405);

    let (status, marked) = call(
        &db,
        "POST",
        "/api/duplicates/not-duplicates",
        Some(json!({ "keys": ["EXCL0001", "EXCL0002"] })),
    );
    assert_eq!(status, 200);
    assert_eq!(marked, json!({ "ok": true }));

    let (_, after) = call(&db, "GET", "/api/duplicates", None);
    assert_eq!(after["total"], 0);
    assert_eq!(after["sets"], json!([]));

    let (status, _) = call(
        &db,
        "POST",
        "/api/duplicates/not-duplicates",
        Some(json!({ "keys": "EXCL0001" })),
    );
    assert_eq!(status, 400, "keys must be a list");
}

// ------------------------------------------------------------------------------------------
// maintenance
// ------------------------------------------------------------------------------------------

#[test]
fn maintenance_routes_report_missing_keys_and_validate_their_bodies() {
    let db = search_library();
    let (status, res) = call(
        &db,
        "POST",
        "/api/maintenance/erase",
        Some(json!({ "keys": ["NOPE0000"] })),
    );
    assert_eq!(status, 200, "{res}");
    assert_eq!(res["erased"], 0);
    assert_eq!(res["missing"], json!(["NOPE0000"]));
    assert_eq!(
        call(
            &db,
            "POST",
            "/api/maintenance/erase",
            Some(json!({ "keys": "x" }))
        )
        .0,
        400
    );

    // a blank new name is refused, a case-only change goes through
    let (status, _) = call(
        &db,
        "POST",
        "/api/maintenance/tags/rename",
        Some(json!({ "from": "ml", "to": "  " })),
    );
    assert_eq!(status, 400);
    assert_eq!(row_tags(&db, "AAAAAAA1"), vec!["imaging", "ml"]);
    let (status, _) = call(
        &db,
        "POST",
        "/api/maintenance/tags/rename",
        Some(json!({ "from": "ml", "to": "ML" })),
    );
    assert_eq!(status, 200);
    assert_eq!(row_tags(&db, "AAAAAAA1"), vec!["ML", "imaging"]);
}

// ------------------------------------------------------------------------------------------
// references (no network: the routes answer before any request is made)
// ------------------------------------------------------------------------------------------

#[test]
fn reference_routes_answer_404_and_400_without_a_request() {
    let db = search_library();
    assert_eq!(
        call(&db, "GET", "/api/references/NOPE0000", None).0,
        404,
        "unknown item"
    );
    assert_eq!(
        call(&db, "GET", "/api/references/lookup", None).0,
        400,
        "doi or title is required"
    );
    assert_eq!(
        call(&db, "POST", "/api/references/add", Some(json!({}))).0,
        400,
        "doi or reference is required"
    );
}
