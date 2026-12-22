//! Headless GPUI UI tests for standalone `.bib` live two-way sync and bidirectional Better
//! BibTeX auto-exports.

use std::fs;

use gpui::{AppContext as _, TestAppContext};
use serde_json::json;
use zn_base::traits::{SqlBackend as _, SqlValue};
use zn_ui_state::{AppState, LibraryView};
use zn_test_fixtures::TempLibraryFixture;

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

#[gpui::test]
fn standalone_bib_file_opens_edits_saves_and_reloads_external_changes(cx: &mut TestAppContext) {
    let fixture = TempLibraryFixture::empty("live-bib-standalone").expect("fixture");
    insert_article(
        &fixture,
        "MAIN0001",
        "Lovelace",
        2024,
        "Main Library Anchor Article",
    );
    let db_path = fixture.db_path_str().unwrap().to_owned();
    let bib_path = fixture.dir.join("refs.bib");
    let initial_bib = r#"% Header comment preserved by live bib sync

@preamble{"\providecommand{\noopsort}[1]{}"}

@article{smith2020,
  author = {Ada Smith},
  title = {Original Radiology Study},
  journal = {Journal of Testing},
  year = {2020},
  bdsk-url-1 = {https://example.org/smith-local}
}

@article{jones2021,
  author = {Grace Jones},
  title = {Untouched Paper Title},
  journal = {Annals of Computing},
  year = {2021}
}
"#;
    fs::write(&bib_path, initial_bib).expect("write initial .bib");

    let bib_path_for_test = bib_path.clone();
    crate::run_test_app_with_fixture(cx, fixture, move |_fixture, cx| {
        let state = cx.new(|_| AppState::open(Some(db_path.clone()), false).expect("open library"));
        state.update(cx, |app, cx| {
            assert!(app.standalone_bib_status().is_none());
            assert_eq!(app.items.len(), 1);
            assert_eq!(app.items[0].title, "Main Library Anchor Article");

            app.open_bib_file(&bib_path_for_test, cx)
                .expect("open standalone .bib file");

            let status = app
                .standalone_bib_status()
                .expect("standalone .bib status active");
            assert_eq!(status.file_name, "refs.bib");
            assert_eq!(app.items.len(), 2);

            let smith_key = app
                .items
                .iter()
                .find(|it| it.title == "Original Radiology Study")
                .expect("smith2020 item loaded")
                .key
                .clone();

            app.patch_item_field(&smith_key, "title", json!("Updated Radiology Study"), cx);
            app.save_standalone_bib_now(cx);

            let on_disk = fs::read_to_string(&bib_path_for_test).expect("read saved .bib");
            assert!(
                on_disk.contains("% Header comment preserved by live bib sync"),
                "header comment lost:\n{on_disk}"
            );
            assert!(
                on_disk.contains("@preamble"),
                "@preamble lost:\n{on_disk}"
            );
            let normalized_disk = on_disk.replace(['{', '}'], "");
            assert!(
                normalized_disk.contains("Updated Radiology Study"),
                "edited title missing:\n{on_disk}"
            );
            assert!(
                on_disk.contains("Untouched Paper Title"),
                "untouched entry lost:\n{on_disk}"
            );
            assert!(
                on_disk.contains("bdsk-url-1")
                    && on_disk.contains("https://example.org/smith-local"),
                "custom bdsk-url-1 field lost:\n{on_disk}"
            );

            // External editor appends a 3rd entry to disk; live sync reloads it into the list.
            let mut updated_disk = on_disk;
            updated_disk.push_str(
                "\n@article{turing1950,\n  author = {Alan Turing},\n  title = {Computing Machinery and Intelligence},\n  journal = {Mind},\n  year = {1950}\n}\n",
            );
            fs::write(&bib_path_for_test, updated_disk).expect("append 3rd entry externally");

            app.poll_live_bib_now(cx);
            assert_eq!(app.items.len(), 3, "expected 3 items after external append");
            assert!(
                app.items
                    .iter()
                    .any(|it| it.title == "Computing Machinery and Intelligence"),
                "appended entry missing from items"
            );

            app.close_bib_file(cx).expect("return to main library");
            assert!(app.standalone_bib_status().is_none());
            assert_eq!(app.items.len(), 1);
            assert_eq!(app.items[0].title, "Main Library Anchor Article");
        });
    });
}

#[gpui::test]
fn bidirectional_auto_export_toggle_persists_and_syncs_external_add(cx: &mut TestAppContext) {
    let fixture = TempLibraryFixture::empty("live-bib-bidir").expect("fixture");
    insert_article(
        &fixture,
        "SMITH001",
        "Smith",
        2020,
        "Initial Paper in Collection",
    );
    let db_path = fixture.db_path_str().unwrap().to_owned();
    let bib_path = fixture.dir.join("exports").join("linked.bib");
    let bib_str = bib_path.to_string_lossy().into_owned();

    let bib_path_for_test = bib_path.clone();
    crate::run_test_app_with_fixture(cx, fixture, move |_fixture, cx| {
        let state = cx.new(|_| AppState::open(Some(db_path.clone()), false).expect("open library"));
        state.update(cx, |app, cx| {
            app.create_new_collection("Linked Paper", None, cx);
            let col_key = app
                .collections
                .iter()
                .find(|c| c.name == "Linked Paper")
                .expect("created collection")
                .key
                .clone();
            app.add_items_to_collection(&["SMITH001".to_owned()], &col_key, cx);

            app.bbt_add_auto_export(&bib_str, "betterbibtex", Some(col_key.clone()), false, cx)
                .expect("register auto-export");
            let exports = app.bbt_auto_exports();
            assert_eq!(exports.len(), 1);
            let ae_id = exports[0].id;
            assert!(!exports[0].options.bidirectional);

            app.toggle_auto_export_bidirectional(ae_id, true, cx);
            assert!(
                app.bbt_auto_exports()[0].options.bidirectional,
                "bidirectional = true must persist"
            );
            app.toggle_auto_export_bidirectional(ae_id, false, cx);
            assert!(
                !app.bbt_auto_exports()[0].options.bidirectional,
                "bidirectional = false must persist"
            );
            app.toggle_auto_export_bidirectional(ae_id, true, cx);
            assert!(
                app.bbt_auto_exports()[0].options.bidirectional,
                "re-enabling bidirectional must persist"
            );

            // Establish baseline before external edit.
            app.poll_live_bib_now(cx);

            let mut disk_text =
                fs::read_to_string(&bib_path_for_test).expect("read linked .bib export");
            disk_text.push_str(
                "\n@article{shannon1948,\n  author = {Claude Shannon},\n  title = {A Mathematical Theory of Communication},\n  journal = {Bell System Technical Journal},\n  year = {1948}\n}\n",
            );
            fs::write(&bib_path_for_test, disk_text).expect("append new entry to linked .bib");

            app.poll_live_bib_now(cx);

            app.set_view(LibraryView::Collection(col_key.clone()), cx);
            assert!(
                app.items
                    .iter()
                    .any(|it| it.title == "A Mathematical Theory of Communication"),
                "externally added .bib entry must import into the linked collection"
            );
        });
    });
}
