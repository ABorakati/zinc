//! Web / Browser Connector E2E against Live `AppState` + `zn-services` in Headless GPUI. The Word,
//! HTTP contract and shared-core scenarios that need no GPUI are in
//! `zn-services/tests/extension_sync_e2e/connectors_and_wasm.rs`.
//!
//! 100% offline; never touches `data/library.sqlite`.

use std::fs;
use std::time::Duration;

use gpui::TestAppContext;
use serde_json::{json, Value};
use zn_base::traits::{SqlBackend, SqlValue};
use zn_db::db::items::{create_item, CreateItemOptions};
use zn_sync::websync::zip::{write_zip, ZipWriteEntry};
use zn_test_fixtures::{seed_keys, EnvIsolationGuard, TempLibraryFixture};
use zn_ui_state::{ActiveTab, LibraryView};
use zn_ui_tests::ZnTestHarness;
use zn_ui_webview::percent_encode_query_value;

/// The browser saves a paper and then, in later requests, its PDF. Both are Zinc's own writes: the
/// list shows them, and nothing says that another program changed the library.
#[gpui::test]
fn a_pdf_added_by_the_browser_is_not_an_outside_change(cx: &mut TestAppContext) {
    let fixture = TempLibraryFixture::seeded("connector-pdf").expect("seed fixture");
    let _guard = EnvIsolationGuard::enter(Some(&fixture));
    cx.executor().allow_parking();
    cx.set_global(zn_ui_theme::ThemeTokens::default());
    let h = cx.update(|cx| ZnTestHarness::from_fixture(&fixture, cx).expect("mount ZnTestHarness"));
    let port = h.state.read_with(cx, |st, _| st.service_status.connector_port);
    let base = format!("http://127.0.0.1:{port}/connector");
    let agent = http_agent();
    let poll = |cx: &mut TestAppContext| {
        h.state.update(cx, |st, cx| st.poll_service_events(cx));
        cx.run_until_parked();
    };
    // Longer than the pause between two looks at the library file, asking as often as the app does.
    let look_for_changes = |cx: &mut TestAppContext| {
        let started = std::time::Instant::now();
        while started.elapsed() < zn_services::DEFAULT_POLL_INTERVAL + Duration::from_millis(700) {
            std::thread::sleep(Duration::from_millis(100));
            poll(cx);
        }
    };
    let toasts = |cx: &TestAppContext| -> Vec<String> {
        h.state.read_with(cx, |st, _| st.toasts.iter().map(|t| t.title.to_string()).collect())
    };

    let item = json!({ "id": "one", "itemType": "journalArticle", "title": "Saved with its PDF" });
    let saved = agent
        .post(&format!("{base}/saveItems"))
        .header("Content-Type", "application/json")
        .send(json!({ "sessionID": "pdf-1", "items": [item] }).to_string())
        .expect("saveItems");
    assert_eq!(saved.status().as_u16(), 201);
    poll(cx);
    assert_eq!(toasts(cx), ["Saved from Browser Connector"]);

    let metadata = json!({
        "sessionID": "pdf-1", "parentItemID": "one", "title": "Full Text PDF",
        "url": "https://example.org/one.pdf", "contentType": "application/pdf",
    });
    let attached = agent
        .post(&format!("{base}/saveAttachment"))
        .header("Content-Type", "application/pdf")
        .header("X-Metadata", metadata.to_string())
        .send(&b"%PDF-1.4\n%%EOF\n"[..])
        .expect("saveAttachment");
    assert_eq!(attached.status().as_u16(), 201);
    look_for_changes(cx);
    assert_eq!(toasts(cx), ["Saved from Browser Connector"]);
    let attachments = h.state.read_with(cx, |st, _| {
        let item = st.items.iter().find(|it| it.title == "Saved with its PDF");
        item.map(|it| it.attachment_count)
    });
    assert_eq!(attachments, Some(1), "the list was not brought up to date");

    // A saved web page is a new item, so it gets the usual message.
    let page = agent
        .post(&format!("{base}/saveSnapshot"))
        .header("Content-Type", "application/json")
        .send(json!({ "sessionID": "page-1", "url": "https://example.org/", "title": "A page" }).to_string())
        .expect("saveSnapshot");
    assert_eq!(page.status().as_u16(), 201);
    look_for_changes(cx);
    assert_eq!(toasts(cx), ["Saved from Browser Connector", "Saved from Browser Connector"]);

    // Another program's change is still noticed when the browser only asks something.
    let other = fixture.open_db().expect("second connection");
    other.execute("UPDATE items SET year = year", &[]).expect("outside change");
    let asked = agent
        .post(&format!("{base}/getSelectedCollection"))
        .header("Content-Type", "application/json")
        .send("{}")
        .expect("getSelectedCollection");
    assert_eq!(asked.status().as_u16(), 200);
    look_for_changes(cx);
    assert_eq!(toasts(cx).last().map(String::as_str), Some("Library updated externally"));
}

/// An assistant that uses Zinc's MCP server works through Zinc, so its change is not one of another program.
#[gpui::test]
fn a_change_by_an_assistant_is_not_an_outside_change(cx: &mut TestAppContext) {
    let fixture = TempLibraryFixture::seeded("assistant-change").expect("seed fixture");
    let _guard = EnvIsolationGuard::enter(Some(&fixture));
    cx.executor().allow_parking();
    cx.set_global(zn_ui_theme::ThemeTokens::default());
    let h = cx.update(|cx| ZnTestHarness::from_fixture(&fixture, cx).expect("mount ZnTestHarness"));
    let poll = |cx: &mut TestAppContext| {
        let started = std::time::Instant::now();
        while started.elapsed() < zn_services::DEFAULT_POLL_INTERVAL + Duration::from_millis(700) {
            h.state.update(cx, |st, cx| st.poll_service_events(cx));
            cx.run_until_parked();
            std::thread::sleep(Duration::from_millis(50));
        }
        h.state.read_with(cx, |st, _| st.toasts.iter().map(|t| t.title.to_string()).collect::<Vec<_>>())
    };
    poll(cx);
    let (url, token) = h.state.read_with(cx, |st, _| st.local_server_access()).expect("local server");
    let update = json!({
        "jsonrpc": "2.0", "id": 1, "method": "tools/call",
        "params": { "name": "update_item", "arguments": {
            "key": seed_keys::ITEM_LANCET, "fields": { "title": "Changed by an assistant" }
        } },
    });
    let answer = http_agent()
        .post(&format!("{url}/mcp"))
        .header("Content-Type", "application/json")
        .header("Authorization", &format!("Bearer {token}"))
        .send(update.to_string())
        .expect("update_item")
        .body_mut()
        .read_to_string()
        .expect("answer");
    assert_eq!(poll(cx), Vec::<String>::new());
    let changed = h.state.read_with(cx, |st, _| st.items.iter().any(|it| it.title == "Changed by an assistant"));
    assert!(changed, "the list shows the change: {answer}");

    let other = fixture.open_db().expect("second connection");
    other.execute("UPDATE items SET year = year", &[]).expect("outside change");
    assert_eq!(poll(cx), ["Library updated externally"]);
}

/// The background check of the citation keys starts right after another program changed the library.
/// It must not pass that change off as Zinc's own.
#[gpui::test]
fn the_citation_key_check_does_not_hide_an_outside_change(cx: &mut TestAppContext) {
    let fixture = TempLibraryFixture::seeded("outside-change").expect("seed fixture");
    let _guard = EnvIsolationGuard::enter(Some(&fixture));
    cx.executor().allow_parking();
    cx.set_global(zn_ui_theme::ThemeTokens::default());
    let h = cx.update(|cx| ZnTestHarness::from_fixture(&fixture, cx).expect("mount ZnTestHarness"));
    let poll_for = |cx: &mut TestAppContext, time: Duration| {
        let started = std::time::Instant::now();
        while started.elapsed() < time {
            h.state.update(cx, |st, cx| st.poll_service_events(cx));
            cx.run_until_parked();
            std::thread::sleep(Duration::from_millis(50));
        }
    };
    poll_for(cx, Duration::from_millis(600));

    let other = fixture.open_db().expect("second connection");
    other.execute("UPDATE items SET year = year", &[]).expect("outside change");
    h.state.update(cx, |st, _| st.bump_items_revision());
    poll_for(cx, zn_services::DEFAULT_POLL_INTERVAL + Duration::from_millis(700));
    let toasts: Vec<String> =
        h.state.read_with(cx, |st, _| st.toasts.iter().map(|t| t.title.to_string()).collect());
    assert_eq!(toasts, ["Library updated externally"]);
}

/// The browser saves into the group that is open in the window, and another library picked in the browser moves the
/// paper there.
#[gpui::test]
fn the_browser_saves_into_the_group_that_is_open(cx: &mut TestAppContext) {
    let fixture = TempLibraryFixture::seeded("connector-group").expect("seed fixture");
    let group = "INSERT INTO libraries(id, type, group_id, name, editable, files_editable) VALUES(2, 'group', 98, 'Lab', 1, 1);
                 INSERT INTO collections(key, name, library_id) VALUES('LABCOLL1', 'Papers', 2);";
    fixture.open_db().expect("open library").execute_batch(group).expect("group");
    crate::run_test_app_with_fixture(cx, fixture, |fixture, cx| {
        let h = ZnTestHarness::from_fixture(fixture, cx).expect("mount ZnTestHarness");
        let base = format!("http://127.0.0.1:{}", h.state.read(cx).service_status.connector_port);
        let post = |path: &str, body: Value| {
            let request = http_agent().post(&format!("{base}/connector/{path}")).header("Content-Type", "application/json");
            let answer = request.send(body.to_string()).expect("request");
            assert!(answer.status().is_success(), "{path}: {}", answer.status());
            serde_json::from_str::<Value>(&answer.into_body().read_to_string().unwrap()).unwrap_or_default()
        };
        let titles = |cx: &mut gpui::App, library: i64, view: LibraryView| {
            h.state.update(cx, |st, cx| {
                st.poll_service_events(cx);
                st.switch_library(library, view, cx);
                st.reload_items_sync();
                st.items.iter().map(|item| item.title.to_string()).collect::<Vec<_>>()
            })
        };
        let before = titles(cx, 1, LibraryView::MyLibrary);

        assert!(titles(cx, 2, LibraryView::MyLibrary).is_empty());
        let target = post("getSelectedCollection", json!({}));
        assert_eq!((&target["libraryID"], &target["libraryName"]), (&json!(2), &json!("Lab")));
        post("saveItems", json!({ "sessionID": "S1", "items": [{ "id": "a", "itemType": "book", "title": "From the web" }] }));
        assert_eq!(titles(cx, 2, LibraryView::MyLibrary), ["From the web"]);
        assert_eq!(titles(cx, 1, LibraryView::MyLibrary), before);

        titles(cx, 2, LibraryView::Collection("LABCOLL1".into()));
        assert_eq!(post("getSelectedCollection", json!({}))["id"], "CLABCOLL1");

        post("updateSession", json!({ "sessionID": "S1", "target": "L1", "tags": [], "note": "" }));
        assert!(titles(cx, 2, LibraryView::MyLibrary).is_empty());
        assert_eq!(titles(cx, 1, LibraryView::MyLibrary).len(), before.len() + 1);
        post("updateSession", json!({ "sessionID": "S1", "target": "CLABCOLL1", "tags": [], "note": "" }));
        assert_eq!(titles(cx, 2, LibraryView::Collection("LABCOLL1".into())), ["From the web"]);
    });
}

fn http_agent() -> ureq::Agent {
    ureq::Agent::config_builder()
        .http_status_as_error(false)
        .build()
        .new_agent()
}

// =================================================================================================
// Test 3 — Web / Browser Connector E2E against Live `AppState` in Headless GPUI
// (`POST /connector/saveItems`, `/api/ui/reveal`, `/reader/snapshot`, `/reader/epub`, BBT, MCP)
// =================================================================================================

#[gpui::test]
fn test_3_web_browser_connector_e2e_against_live_headless_gpui_app_state(cx: &mut TestAppContext) {
    let fixture = TempLibraryFixture::seeded("t3-connector-gpui").expect("seed fixture");

    crate::run_test_app_with_fixture(cx, fixture, |fixture, cx| {
        let h = ZnTestHarness::from_fixture(fixture, cx).expect("mount ZnTestHarness");
        let (running, port, initial_count, auth) = {
            let st = h.state.read(cx);
            (
                st.service_status.connector_running,
                st.service_status.connector_port,
                st.items.len(),
                format!("Bearer {}", st.local_api_access_token()),
            )
        };
        assert!(
            running,
            "AppState background connector service must be running"
        );
        assert!(port > 0, "connector port must be bound");
        assert_eq!(initial_count, 8);

        let base = format!("http://127.0.0.1:{port}");
        let agent = http_agent();

        // 1. GET & POST /connector/ping
        let ping_get: Value = serde_json::from_str(
            &agent
                .get(&format!("{base}/connector/ping"))
                .call()
                .expect("GET /connector/ping")
                .into_body()
                .read_to_string()
                .unwrap(),
        )
        .unwrap();
        assert_eq!(ping_get["zinc"], true);
        assert_eq!(ping_get["gpui"], true);

        let ping_post: Value = serde_json::from_str(
            &agent
                .post(&format!("{base}/connector/ping"))
                .header("Content-Type", "application/json")
                .send("{}")
                .expect("POST /connector/ping")
                .into_body()
                .read_to_string()
                .unwrap(),
        )
        .unwrap();
        assert_eq!(ping_post["zinc"], true);
        assert_eq!(ping_post["prefs"]["automaticSnapshots"], true);
        assert_eq!(ping_post["prefs"]["supportsAttachmentUpload"], true);

        // 2. POST /connector/saveItems -> persists to temp SQLite & emits ConnectorEvent::ItemsSaved
        //    -> verified live via AppState::poll_service_events(cx) in headless GPUI!
        let save_resp = agent
            .post(&format!("{base}/connector/saveItems"))
            .header("Content-Type", "application/json")
            .send(
                json!({
                    "items": [{
                        "itemType": "journalArticle",
                        "title": "Connector Saved Clinical Trial on Automated Triage",
                        "creators": [
                            { "creatorType": "author", "firstName": "Grace", "lastName": "Hopper" }
                        ],
                        "publicationTitle": "Nature Medicine",
                        "date": "2026-09-10",
                        "DOI": "10.5555/connector.saved.2026"
                    }]
                })
                .to_string(),
            )
            .expect("POST /connector/saveItems");
        assert_eq!(save_resp.status().as_u16(), 201);
        let save_json: Value =
            serde_json::from_str(&save_resp.into_body().read_to_string().unwrap()).unwrap();
        assert_eq!(save_json["count"], 1);
        let saved_key = save_json["saved"][0]
            .as_str()
            .expect("saved key")
            .to_owned();

        // Drain into headless GPUI AppState
        h.state.update(cx, |st, cx| st.poll_service_events(cx));
        {
            let st = h.state.read(cx);
            assert_eq!(
                st.items.len(),
                initial_count + 1,
                "AppState must reload newly saved connector item"
            );
            assert!(
                st.items.iter().any(|it| it.key == saved_key
                    && it.title == "Connector Saved Clinical Trial on Automated Triage"),
                "saved connector item must appear in headless AppState items"
            );
            assert!(
                st.toasts
                    .iter()
                    .any(|t| t.title == "Saved from Browser Connector"),
                "expected Saved from Browser Connector toast"
            );
        }

        // 3. POST /api/ui/reveal { key, open: true } -> AppState selects item & opens its PDF reader tab!
        let rev_resp = agent
            .post(&format!("{base}/api/ui/reveal"))
            .header("Content-Type", "application/json")
            .header("Authorization", &auth)
            .send(json!({ "key": seed_keys::ITEM_LANCET, "open": true }).to_string())
            .expect("POST /api/ui/reveal");
        assert_eq!(rev_resp.status().as_u16(), 200);
        let rev_json: Value =
            serde_json::from_str(&rev_resp.into_body().read_to_string().unwrap()).unwrap();
        assert_eq!(rev_json["ok"], true);
        assert_eq!(rev_json["opened"], seed_keys::ATT_LANCET_PDF);

        h.state.update(cx, |st, cx| st.poll_service_events(cx));
        {
            let st = h.state.read(cx);
            assert_eq!(
                st.primary_selected.as_deref(),
                Some(seed_keys::ITEM_LANCET),
                "reveal must select the target item in AppState"
            );
            assert_eq!(
                st.active_tab,
                ActiveTab::Reader(seed_keys::ATT_LANCET_PDF.to_owned()),
                "reveal with open=true must activate the item's PDF reader tab"
            );
            assert!(
                st.reader_tabs
                    .iter()
                    .any(|t| t.id == seed_keys::ATT_LANCET_PDF
                        && t.item_key == seed_keys::ITEM_LANCET),
                "reader_tabs must contain the opened PDF attachment tab"
            );
        }

        // 4. GET /reader/snapshot + /reader/asset + path traversal protection
        let snap_dir = fixture.dir.join("snapshot");
        fs::create_dir_all(&snap_dir).expect("create snapshot dir");
        let snap_html = snap_dir.join("article.html");
        let snap_css = snap_dir.join("paper.css");
        fs::write(
            &snap_html,
            r#"<!doctype html><html><head><link rel="stylesheet" href="paper.css"></head><body><h1>Archived Snapshot</h1></body></html>"#,
        )
        .expect("write snapshot html");
        fs::write(&snap_css, "h1 { color: #2B5FA8; }").expect("write snapshot css");

        // `/reader/*` serves only files of library attachments.
        let epub_path = fixture.dir.join("monograph.epub");
        {
            let db = fixture.open_db().expect("open fixture db");
            for (path, content_type) in
                [(&snap_html, "text/html"), (&epub_path, "application/epub+zip")]
            {
                let attachment = json!({
                    "itemType": "attachment",
                    "title": "Reader file",
                    "linkMode": "linked_file",
                    "contentType": content_type,
                });
                let item = create_item(
                    &db,
                    attachment.as_object().expect("object"),
                    None,
                    CreateItemOptions::default(),
                )
                .expect("attachment item");
                db.execute(
                    "UPDATE attachments SET path = ? WHERE item_key = ?",
                    &[
                        SqlValue::Text(path.to_string_lossy().into_owned()),
                        SqlValue::Text(item.data["key"].as_str().expect("key").to_owned()),
                    ],
                )
                .expect("record the path");
            }
        }

        let enc_snap = percent_encode_query_value(&snap_html.to_string_lossy());
        let snap_resp = agent
            .get(&format!("{base}/reader/snapshot?path={enc_snap}"))
            .call()
            .expect("GET /reader/snapshot");
        assert_eq!(snap_resp.status().as_u16(), 200);
        let snap_body = snap_resp.into_body().read_to_string().unwrap();
        assert!(snap_body.contains("<h1>Archived Snapshot</h1>"));
        assert!(snap_body.contains("/reader/asset?base=") && snap_body.contains("&rel=paper.css"));

        let enc_base = percent_encode_query_value(&snap_dir.to_string_lossy());
        let asset_resp = agent
            .get(&format!(
                "{base}/reader/asset?base={enc_base}&rel=paper.css"
            ))
            .call()
            .expect("GET /reader/asset");
        assert_eq!(asset_resp.status().as_u16(), 200);
        assert!(asset_resp
            .into_body()
            .read_to_string()
            .unwrap()
            .contains("#2B5FA8"));

        let trav_resp = agent
            .get(&format!(
                "{base}/reader/asset?base={enc_base}&rel=..%2Flibrary.sqlite"
            ))
            .call()
            .expect("GET traversal");
        assert_eq!(trav_resp.status().as_u16(), 403);

        // 5. GET /reader/epub (valid minimal EPUB archive -> Quiet Paper HTML, scripts stripped)
        let epub_bytes = write_zip(&[
            ZipWriteEntry {
                name: "META-INF/container.xml",
                data: br#"<?xml version="1.0"?><container version="1.0" xmlns="urn:oasis:names:tc:opendocument:xmlns:container"><rootfiles><rootfile full-path="OEBPS/content.opf" media-type="application/oebps-package+xml"/></rootfiles></container>"#,
                deflate: false,
            },
            ZipWriteEntry {
                name: "OEBPS/content.opf",
                data: br#"<?xml version="1.0" encoding="utf-8"?><package xmlns="http://www.idpf.org/2007/opf" version="3.0"><metadata xmlns:dc="http://purl.org/dc/elements/1.1/"><dc:title>Clinical Monograph EPUB</dc:title><dc:creator>Elena Vance</dc:creator></metadata><manifest><item id="ch1" href="ch1.xhtml" media-type="application/xhtml+xml"/></manifest><spine><itemref idref="ch1"/></spine></package>"#,
                deflate: true,
            },
            ZipWriteEntry {
                name: "OEBPS/ch1.xhtml",
                data: br#"<html xmlns="http://www.w3.org/1999/xhtml"><body><h1>Chapter One</h1><p>Quiet Paper EPUB rendering.</p><script>evil()</script></body></html>"#,
                deflate: true,
            },
        ])
        .expect("build minimal EPUB zip");
        fs::write(&epub_path, &epub_bytes).expect("write epub");

        let enc_epub = percent_encode_query_value(&epub_path.to_string_lossy());
        let epub_resp = agent
            .get(&format!("{base}/reader/epub?path={enc_epub}"))
            .call()
            .expect("GET /reader/epub");
        assert_eq!(epub_resp.status().as_u16(), 200);
        let epub_html = epub_resp.into_body().read_to_string().unwrap();
        assert!(epub_html.contains("Clinical Monograph EPUB"));
        assert!(epub_html.contains("Elena Vance"));
        assert!(epub_html.contains("Quiet Paper EPUB rendering."));
        assert!(
            !epub_html.contains("evil()"),
            "EPUB script tags must be stripped"
        );

        // 6. POST /api/bbt/rpc (`item.search`)
        let bbt_resp: Value = serde_json::from_str(
            &agent
                .post(&format!("{base}/api/bbt/rpc"))
                .header("Content-Type", "application/json")
                .header("Authorization", &auth)
                .send(
                    json!({
                        "jsonrpc": "2.0",
                        "id": 42,
                        "method": "item.search",
                        "params": ["Automated Triage"]
                    })
                    .to_string(),
                )
                .expect("POST /api/bbt/rpc")
                .into_body()
                .read_to_string()
                .unwrap(),
        )
        .unwrap();
        assert_eq!(bbt_resp["id"], 42);
        assert!(!bbt_resp["result"].as_array().unwrap().is_empty());

        // 7. POST /mcp (`initialize` + `tools/list` + `tools/call`)
        let mcp_init: Value = serde_json::from_str(
            &agent
                .post(&format!("{base}/mcp"))
                .header("Content-Type", "application/json")
                .header("Authorization", &auth)
                .send(
                    json!({
                        "jsonrpc": "2.0",
                        "id": 1,
                        "method": "initialize",
                        "params": {
                            "protocolVersion": "2025-06-18",
                            "capabilities": {},
                            "clientInfo": { "name": "zn-ui-tests", "version": "0.1.0" }
                        }
                    })
                    .to_string(),
                )
                .expect("MCP initialize")
                .into_body()
                .read_to_string()
                .unwrap(),
        )
        .unwrap();
        assert_eq!(mcp_init["result"]["protocolVersion"], "2025-06-18");
        assert_eq!(mcp_init["result"]["serverInfo"]["name"], "zotero-next");

        let mcp_list: Value = serde_json::from_str(
            &agent
                .post(&format!("{base}/mcp"))
                .header("Content-Type", "application/json")
                .header("Authorization", &auth)
                .send(json!({ "jsonrpc": "2.0", "id": 2, "method": "tools/list" }).to_string())
                .expect("MCP tools/list")
                .into_body()
                .read_to_string()
                .unwrap(),
        )
        .unwrap();
        let mcp_tools = mcp_list["result"]["tools"].as_array().unwrap();
        assert!(mcp_tools.iter().any(|t| t["name"] == "search_library"));
        assert!(mcp_tools.iter().any(|t| t["name"] == "get_item"));

        let mcp_call: Value = serde_json::from_str(
            &agent
                .post(&format!("{base}/mcp"))
                .header("Content-Type", "application/json")
                .header("Authorization", &auth)
                .send(
                    json!({
                        "jsonrpc": "2.0",
                        "id": 3,
                        "method": "tools/call",
                        "params": {
                            "name": "get_item",
                            "arguments": { "key": seed_keys::ITEM_LANCET }
                        }
                    })
                    .to_string(),
                )
                .expect("MCP tools/call get_item")
                .into_body()
                .read_to_string()
                .unwrap(),
        )
        .unwrap();
        let call_text = mcp_call["result"]["content"][0]["text"]
            .as_str()
            .expect("MCP tool result text");
        assert!(
            call_text.contains("Diagnostic accuracy of foundation models"),
            "MCP get_item must return the seeded item details: {call_text}"
        );
    });
}
