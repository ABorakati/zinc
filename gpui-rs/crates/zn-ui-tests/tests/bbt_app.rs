//! Better BibTeX in the desktop app: citation keys made for the whole library and kept up to
//! date, pin / unpin / refresh, automatic exports that rewrite their file after a change,
//! export targets that are refused, "Copy Citation Key" text, and the `/api/bbt/*` routes.

use gpui::AppContext as _;
use std::fs;

use serde_json::{json, Value};
use zn_base::traits::{SqlBackend as _, SqlValue};
use zn_base::types::ApiRequest;
use zn_services::bbt_service::{handle_bbt_api, AutoExportStatus};
use zn_ui_state::AppState;
use zn_ui_tests::{run_headless_gpui_with_fixture, TempLibraryFixture};

const SMITH: &str = "AAAAAAA1";
const JONES: &str = "AAAAAAA2";
const NOTE: &str = "NOTE0001";

fn insert_article(fixture: &TempLibraryFixture, key: &str, last: &str, year: i64, title: &str) {
    let db = fixture.open_db().expect("open fixture");
    let data = json!({
        "key": key,
        "itemType": "journalArticle",
        "title": title,
        "creators": [{"creatorType": "author", "firstName": "Ada", "lastName": last}],
        "date": format!("{year}-05-01"),
    });
    db.execute(
        "INSERT INTO items(key, item_type, title, creators_summary, year, data, date_added, date_modified)
         VALUES(?, 'journalArticle', ?, ?, ?, ?, '2024-03-09T00:00:00Z', '2024-03-09T00:00:00Z')",
        &[
            SqlValue::Text(key.to_owned()),
            SqlValue::Text(title.to_owned()),
            SqlValue::Text(last.to_owned()),
            SqlValue::Integer(year),
            SqlValue::Text(data.to_string()),
        ],
    )
    .expect("insert article");
}

/// Two articles and a child note, as a library that has never had citation keys made.
fn seed_library(label: &str) -> TempLibraryFixture {
    let fixture = TempLibraryFixture::empty(label).expect("fixture");
    insert_article(
        &fixture,
        SMITH,
        "Smith",
        2020,
        "Deep learning for radiology",
    );
    insert_article(
        &fixture,
        JONES,
        "Jones",
        2021,
        "Machine reading of abstracts",
    );
    let db = fixture.open_db().expect("open fixture");
    let note = json!({"key": NOTE, "itemType": "note", "note": "<p>hello</p>"});
    db.execute(
        "INSERT INTO items(key, item_type, parent_key, title, data, date_added, date_modified)
         VALUES(?, 'note', ?, 'hello', ?, '2024-03-09T00:00:00Z', '2024-03-09T00:00:00Z')",
        &[
            SqlValue::Text(NOTE.to_owned()),
            SqlValue::Text(SMITH.to_owned()),
            SqlValue::Text(note.to_string()),
        ],
    )
    .expect("insert note");
    // The library arrives with no keys and nothing waiting to be keyed.
    db.execute("DELETE FROM bbt_dirty", &[])
        .expect("clear dirty");
    fixture
}

fn api(method: &str, path: &str, query: &[(&str, &str)], body: Option<Value>) -> ApiRequest {
    let mut headers = std::collections::BTreeMap::new();
    if body.is_some() {
        headers.insert("content-type".to_owned(), "application/json".to_owned());
    }
    ApiRequest {
        method: method.to_owned(),
        path: path.to_owned(),
        query: query
            .iter()
            .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
            .collect(),
        headers,
        body: body.map(|b| b.to_string().into_bytes()),
    }
}

fn json_of(res: &zn_base::types::ApiResponse) -> Value {
    serde_json::from_slice(&res.body).unwrap_or(Value::Null)
}

#[cfg_attr(
    target_os = "macos",
    ignore = "GPUI's macOS platform must start on the main thread"
)]
#[test]
fn opening_a_library_makes_a_key_for_every_regular_item_and_edits_move_the_key() {
    let fixture = seed_library("bbt-backfill");
    let db_path = fixture.db_path_str().unwrap().to_owned();
    run_headless_gpui_with_fixture(fixture, move |_fixture, cx| {
        let state = cx.new(|_| AppState::open(Some(db_path.clone()), false).expect("open library"));
        // Keys are made in small steps; a second poll finds nothing left.
        state.update(cx, |app, cx| {
            app.bbt_tick_at(0, cx);
            app.bbt_tick_at(0, cx);
        });
        state.update(cx, |app, cx| {
            let (smith, pinned) = app.bbt_key_info(SMITH).expect("smith has a key");
            assert!(!pinned);
            assert!(
                smith.starts_with("smith") && smith.ends_with("2020"),
                "{smith}"
            );
            let (jones, _) = app.bbt_key_info(JONES).expect("jones has a key");
            assert!(
                jones.starts_with("jones") && jones.ends_with("2021"),
                "{jones}"
            );
            assert!(
                app.bbt_key_info(NOTE).is_none(),
                "notes have no citation key"
            );

            // A new year in the item moves its key without any button.
            app.patch_item_field(SMITH, "date", json!("2022-01-01"), cx);
            let (moved, _) = app.bbt_key_info(SMITH).expect("key after edit");
            assert!(moved.ends_with("2022"), "{moved}");
        });
    });
}

#[cfg_attr(
    target_os = "macos",
    ignore = "GPUI's macOS platform must start on the main thread"
)]
#[test]
fn a_pinned_key_survives_refresh_and_unpinning_makes_a_new_one() {
    let fixture = seed_library("bbt-pin");
    let db_path = fixture.db_path_str().unwrap().to_owned();
    run_headless_gpui_with_fixture(fixture, move |fixture, cx| {
        let state = cx.new(|_| AppState::open(Some(db_path.clone()), false).expect("open library"));
        state.update(cx, |app, cx| {
            app.bbt_tick_at(0, cx);
            app.bbt_tick_at(0, cx);

            app.bbt_pin_citekey(SMITH, Some("MyKey2020"), cx);
            assert_eq!(
                app.bbt_key_info(SMITH),
                Some(("MyKey2020".to_owned(), true))
            );

            // A new formula and "Refresh all": the other item changes, the pinned one does not.
            app.bbt_set_text("citekeyFormat", "auth.upper + year", cx)
                .expect("save formula");
            assert!(app.bbt_stale_keys() > 0, "the old key is out of date");
            app.bbt_refresh_citekeys(None, cx);
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
            while app.bbt_refreshing_keys() {
                app.poll_bbt_refresh_keys(cx);
                if !app.bbt_refreshing_keys() {
                    break;
                }
                assert!(
                    std::time::Instant::now() < deadline,
                    "background citation key refresh did not finish in time"
                );
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
            assert_eq!(
                app.bbt_key_info(SMITH),
                Some(("MyKey2020".to_owned(), true))
            );
            let (jones, pinned) = app.bbt_key_info(JONES).expect("jones key");
            assert!(!pinned);
            assert_eq!(jones, "JONES2021");
            assert_eq!(app.bbt_stale_keys(), 0);

            // Unpin: the field is cleared and the formula makes a new key.
            app.bbt_toggle_citekey_pin(SMITH, cx);
            let (smith, pinned) = app.bbt_key_info(SMITH).expect("smith key");
            assert!(!pinned);
            assert_eq!(smith, "SMITH2020");
        });
        // The pin is stored with the item (it syncs), not only in the key table.
        let db = fixture.open_db().expect("open fixture");
        let rows = db
            .query_rows(
                "SELECT json_extract(data, '$.citationKey') AS ck FROM items WHERE key = ?",
                &[SqlValue::Text(SMITH.to_owned())],
            )
            .expect("read item");
        let ck = rows.first().and_then(|r| r.get_str("ck")).unwrap_or("");
        assert_eq!(ck, "", "unpinning clears the Citation Key field");
    });
}

#[cfg_attr(
    target_os = "macos",
    ignore = "GPUI's macOS platform must start on the main thread"
)]
#[test]
fn an_automatic_export_writes_its_file_and_rewrites_it_after_a_change() {
    let fixture = seed_library("bbt-autoexport");
    let db_path = fixture.db_path_str().unwrap().to_owned();
    let out_dir = fixture.dir.join("exports");
    let out = out_dir.join("refs.bib");
    let out_text = out.to_string_lossy().into_owned();
    run_headless_gpui_with_fixture(fixture, move |_fixture, cx| {
        let state = cx.new(|_| AppState::open(Some(db_path.clone()), false).expect("open library"));
        state.update(cx, |app, cx| {
            app.bbt_set_number("autoExportDelay", 0.0, cx)
                .expect("no waiting after a change");
            app.bbt_add_auto_export(&out_text, "betterbibtex", None, false, cx)
                .expect("add the export");
            let first = fs::read_to_string(&out).expect("the file is written at once");
            let (smith_key, _) = app.bbt_key_info(SMITH).expect("key");
            assert!(first.contains(&smith_key), "{first}");
            assert!(!first.contains("zebra crossings study"));
            let exports = app.bbt_auto_exports();
            assert_eq!(exports.len(), 1);
            assert_eq!(exports[0].status, AutoExportStatus::Done);
            assert_eq!(exports[0].count, Some(2));

            // A poll without changes leaves the file alone; an edit rewrites it.
            app.bbt_tick_at(0, cx);
            app.patch_item_field(SMITH, "title", json!("zebra crossings study"), cx);
            app.bbt_tick_at(1_000, cx);
            let second = fs::read_to_string(&out).expect("the file is rewritten");
            assert!(second.contains("zebra crossings study"), "{second}");

            // The write is atomic: no temporary file is left in the folder.
            let names: Vec<String> = fs::read_dir(&out_dir)
                .expect("export folder")
                .filter_map(|e| e.ok())
                .map(|e| e.file_name().to_string_lossy().into_owned())
                .collect();
            assert_eq!(names, vec!["refs.bib".to_owned()]);
            assert_eq!(app.bbt_auto_exports()[0].status, AutoExportStatus::Done);
        });
    });
}

#[cfg_attr(
    target_os = "macos",
    ignore = "GPUI's macOS platform must start on the main thread"
)]
#[test]
fn protected_folders_odd_files_and_foreign_files_are_refused() {
    let fixture = seed_library("bbt-refused");
    let db_path = fixture.db_path_str().unwrap().to_owned();
    let notes = fixture.dir.join("thesis.txt");
    fs::write(&notes, "my thesis notes, not an export").expect("write a foreign file");
    let notes_text = notes.to_string_lossy().into_owned();
    run_headless_gpui_with_fixture(fixture, move |_fixture, cx| {
        let state = cx.new(|_| AppState::open(Some(db_path.clone()), false).expect("open library"));
        state.update(cx, |app, cx| {
            for bad in [
                "C:\\Windows\\refs.bib",
                "/etc/refs.bib",
                "/home/me/.ssh/refs.bib",
                "refs.bib",
                "/home/me/refs.exe",
            ] {
                assert!(
                    app.bbt_add_auto_export(bad, "betterbibtex", None, false, cx)
                        .is_err(),
                    "{bad} must be refused"
                );
            }
            assert!(app.bbt_auto_exports().is_empty(), "nothing was saved");

            // A file that is not a bibliography export is never overwritten.
            app.bbt_add_auto_export(&notes_text, "betterbibtex", None, false, cx)
                .expect("the export is saved, its first run fails");
            let exports = app.bbt_auto_exports();
            assert_eq!(exports.len(), 1);
            assert_eq!(exports[0].status, AutoExportStatus::Error);
            assert!(
                exports[0]
                    .error
                    .as_deref()
                    .is_some_and(|e| e.contains("refusing to overwrite")),
                "{:?}",
                exports[0].error
            );
            assert_eq!(
                fs::read_to_string(&notes_text).unwrap(),
                "my thesis notes, not an export"
            );
        });
    });
}

#[cfg_attr(
    target_os = "macos",
    ignore = "GPUI's macOS platform must start on the main thread"
)]
#[test]
fn copy_citation_key_text_follows_the_quick_copy_settings() {
    let fixture = seed_library("bbt-copy");
    let db_path = fixture.db_path_str().unwrap().to_owned();
    run_headless_gpui_with_fixture(fixture, move |_fixture, cx| {
        let state = cx.new(|_| AppState::open(Some(db_path.clone()), false).expect("open library"));
        state.update(cx, |app, cx| {
            app.bbt_tick_at(0, cx);
            app.bbt_tick_at(0, cx);
            let (smith, _) = app.bbt_key_info(SMITH).expect("key");
            let (jones, _) = app.bbt_key_info(JONES).expect("key");
            let one = vec![SMITH.to_owned()];
            let both = vec![SMITH.to_owned(), JONES.to_owned()];

            assert_eq!(
                app.bbt_copy_text(&one).unwrap(),
                format!("\\cite{{{smith}}}")
            );
            assert_eq!(
                app.bbt_copy_text(&both).unwrap(),
                format!("\\cite{{{smith},{jones}}}")
            );

            app.bbt_set_text("citeCommand", "citep", cx).unwrap();
            assert_eq!(
                app.bbt_copy_text(&one).unwrap(),
                format!("\\citep{{{smith}}}")
            );

            app.bbt_set_text("quickCopy", "pandoc", cx).unwrap();
            assert_eq!(app.bbt_copy_text(&one).unwrap(), format!("[@{smith}]"));
            app.bbt_set_text("quickCopy", "typst", cx).unwrap();
            assert_eq!(app.bbt_copy_text(&one).unwrap(), format!("@{smith}"));

            // Items without a citation key are left out; a selection of only those has no text.
            app.bbt_set_text("quickCopy", "key", cx).unwrap();
            let with_note = vec![SMITH.to_owned(), NOTE.to_owned()];
            assert_eq!(app.bbt_copy_text(&with_note).unwrap(), smith);
            let err = app.bbt_copy_text(&[NOTE.to_owned()]).unwrap_err();
            assert!(err.contains("none of these items"), "{err}");

            // A format that does not exist is refused instead of being saved.
            assert!(app.bbt_set_text("quickCopy", "nonsense", cx).is_err());
        });
    });
}

#[test]
fn the_api_routes_pin_cite_and_manage_automatic_exports() {
    let fixture = seed_library("bbt-api");
    let db = fixture.open_db().expect("open fixture");
    let out = fixture.dir.join("api-refs.bib");
    let out_text = out.to_string_lossy().into_owned();

    let res = handle_bbt_api(&db, &api("GET", "/api/bbt/keys", &[("items", SMITH)], None))
        .expect("route is handled");
    assert_eq!(res.status, 200);
    let key = json_of(&res)["keys"][SMITH]["key"]
        .as_str()
        .expect("a key")
        .to_owned();
    assert!(key.starts_with("smith"), "{key}");

    let pin = api(
        "POST",
        "/api/bbt/pin",
        &[],
        Some(json!({"itemKey": SMITH, "key": "Pinned1"})),
    );
    let res = handle_bbt_api(&db, &pin).unwrap();
    assert_eq!(res.status, 200);
    assert_eq!(json_of(&res), json!({"key": "Pinned1", "pinned": true}));

    let cite = api(
        "POST",
        "/api/bbt/cite",
        &[],
        Some(json!({"items": [SMITH], "format": "pandoc"})),
    );
    assert_eq!(
        json_of(&handle_bbt_api(&db, &cite).unwrap())["text"],
        "[@Pinned1]"
    );

    // Settings: a bad formula is refused, a good one is saved.
    let bad = api(
        "POST",
        "/api/bbt/settings",
        &[],
        Some(json!({"citekeyFormat": "shorttitle("})),
    );
    assert_eq!(handle_bbt_api(&db, &bad).unwrap().status, 400);
    let good = api(
        "POST",
        "/api/bbt/settings",
        &[],
        Some(json!({"citekeyFormat": "auth.lower"})),
    );
    let res = handle_bbt_api(&db, &good).unwrap();
    assert_eq!(res.status, 200);
    assert_eq!(json_of(&res)["settings"]["citekeyFormat"], "auth.lower");

    // Automatic exports: a system folder is refused, a user folder works and can be removed.
    let protected = api(
        "POST",
        "/api/bbt/autoexports",
        &[],
        Some(json!({"path": "/etc/refs.bib", "format": "betterbibtex"})),
    );
    assert_eq!(handle_bbt_api(&db, &protected).unwrap().status, 400);
    let add = api(
        "POST",
        "/api/bbt/autoexports",
        &[],
        Some(json!({"path": out_text, "format": "betterbibtex"})),
    );
    let res = handle_bbt_api(&db, &add).unwrap();
    assert_eq!(res.status, 200, "{}", String::from_utf8_lossy(&res.body));
    let created = json_of(&res);
    assert_eq!(created["status"], "done");
    assert!(fs::read_to_string(&out).unwrap().contains("Pinned1"));
    let id = created["id"].as_i64().expect("export id");
    let list = handle_bbt_api(&db, &api("GET", "/api/bbt/autoexports", &[], None)).unwrap();
    assert_eq!(json_of(&list)["exports"].as_array().map(Vec::len), Some(1));
    let remove = api(
        "POST",
        "/api/bbt/autoexports/remove",
        &[],
        Some(json!({"id": id})),
    );
    assert_eq!(
        json_of(&handle_bbt_api(&db, &remove).unwrap())["removed"],
        true
    );

    // The JSON-RPC route is not handled here, and other paths are left alone.
    assert!(handle_bbt_api(&db, &api("POST", "/api/bbt/rpc", &[], Some(json!({})))).is_none());
    assert!(handle_bbt_api(&db, &api("GET", "/api/items", &[], None)).is_none());
}
