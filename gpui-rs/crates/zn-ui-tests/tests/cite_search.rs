//! Citing finds every paper of the library, whatever list the main window shows.

use std::io::{Read as _, Write as _};
use std::net::TcpStream;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use gpui::{AppContext as _, Entity, TestAppContext, VisualTestContext, px, size};
use serde_json::{Value, json};
use zn_test_fixtures::{EnvIsolationGuard, TempLibraryFixture, seed_keys};
use zn_ui_chrome::{EdgeCiteSidebarView, IntegrationDialogView};
use zn_ui_state::{
    ActiveDialog, AppState, CiteQuery, CiteSearch, LibraryView, UniversalCiteFormat,
};
use zn_ui_theme::bind_text_input_keys;

fn open_state(fixture: &TempLibraryFixture, cx: &mut TestAppContext) -> Entity<AppState> {
    let app = AppState::open(Some(fixture.db_path_str().unwrap().to_owned()), false)
        .expect("open temp library");
    cx.update(|cx| {
        bind_text_input_keys(cx);
        cx.set_global(app.build_theme_tokens());
    });
    let state = cx.update(|cx| cx.new(|_| app));
    cx.run_until_parked();
    state
}

/// Add a paper below nothing, or a note or file below `parent`.
fn add(st: &AppState, key: &str, kind: &str, data: Value, library: i64, parent: Option<&str>) {
    let text = |name: &str| data[name].as_str().unwrap_or_default().replace('\'', "''");
    let creators = data["creators"]
        .as_array()
        .and_then(|all| all.first()?["lastName"].as_str())
        .unwrap_or_default()
        .replace('\'', "''");
    let year = data["date"].as_str().unwrap_or("NULL");
    let parent = parent.map_or("NULL".to_owned(), |key| format!("'{key}'"));
    let mut whole = data.clone();
    whole["key"] = key.into();
    whole["itemType"] = kind.into();
    let whole = whole.to_string().replace('\'', "''");
    st.db()
        .execute_batch(&format!(
            "INSERT INTO items(key, item_type, parent_key, title, creators_summary, year, data, \
             date_added, date_modified, library_id) VALUES('{key}', '{kind}', {parent}, \
             '{}', '{creators}', {year}, '{whole}', '2020-01-01T00:00:00Z', \
             '2020-01-01T00:00:00Z', {library});",
            text("title"),
        ))
        .unwrap();
}

fn add_group(st: &mut AppState) {
    st.db()
        .execute_batch(
            "INSERT INTO libraries(id, type, group_id, name, editable, files_editable)
             VALUES(2, 'group', 98, 'Lab', 1, 1);",
        )
        .unwrap();
    st.reload_all_sync();
}

fn open_window(
    state: &Entity<AppState>,
    cx: &mut TestAppContext,
) -> (Entity<IntegrationDialogView>, VisualTestContext) {
    let st = state.clone();
    let (view, vcx) = cx.add_window_view(move |_, cx| IntegrationDialogView::new(st, true, cx));
    let mut vcx = vcx.clone();
    vcx.simulate_resize(size(px(600.), px(600.)));
    vcx.run_until_parked();
    (view, vcx)
}

fn press(vcx: &mut VisualTestContext, keys: &str) {
    vcx.simulate_keystrokes(keys);
    vcx.run_until_parked();
}

fn read_all(state: &Entity<AppState>, notes: bool, cx: &mut TestAppContext) -> Entity<CiteSearch> {
    let search = cx.update(|cx| cx.new(|_| CiteSearch::default()));
    search.update(cx, |search, cx| search.keep_ready(state, notes, cx));
    cx.run_until_parked();
    search
}

fn keys(search: &Entity<CiteSearch>, text: &str, cx: &TestAppContext) -> Vec<String> {
    search.read_with(cx, |search, _| {
        search
            .find(&CiteQuery {
                text,
                open_library: 1,
                limit: 40,
                ..Default::default()
            })
            .into_iter()
            .map(|found| found.item.key)
            .collect()
    })
}

#[gpui::test]
fn a_paper_outside_the_open_collection_is_found_and_cited(cx: &mut TestAppContext) {
    let fixture = TempLibraryFixture::seeded("cite-outside").unwrap();
    let _env = EnvIsolationGuard::enter(Some(&fixture));
    let state = open_state(&fixture, cx);
    state.update(cx, |st, cx| {
        st.set_view(LibraryView::Collection(seed_keys::COL_SYSTEMS.into()), cx);
        st.set_universal_picker_last_format(UniversalCiteFormat::CitationKey, cx);
        st.reload_all_sync();
        assert!(
            st.items
                .iter()
                .all(|item| item.key != seed_keys::ITEM_LANCET)
        );
        st.open_universal_cite_picker(cx);
    });

    let (view, mut window) = open_window(&state, cx);
    window.simulate_input("patel2026foundation");
    window.run_until_parked();
    assert!(window.debug_bounds("integration-result-0").is_some());
    press(&mut window, "enter");
    assert_eq!(window.read(|cx| view.read(cx).cluster_len()), 1);

    let st = state.clone();
    state.update(cx, |st, cx| st.set_edge_cite_sidebar_open(true, cx));
    let (sidebar, vcx) = cx.add_window_view(move |_, cx| EdgeCiteSidebarView::new(st, cx));
    vcx.simulate_resize(size(px(380.), px(700.)));
    vcx.update(|window, cx| window.focus(&sidebar.read(cx).input_focus_handle(cx), cx));
    vcx.simulate_input("patel2026foundation");
    vcx.run_until_parked();
    assert!(vcx.debug_bounds("edge-cite-item-0").is_some());
}

#[gpui::test]
fn the_trash_files_and_notes_are_not_offered(cx: &mut TestAppContext) {
    let fixture = TempLibraryFixture::seeded("cite-trash").unwrap();
    let _env = EnvIsolationGuard::enter(Some(&fixture));
    let state = open_state(&fixture, cx);
    state.update(cx, |st, cx| {
        add(
            st,
            "GONE0001",
            "book",
            json!({ "title": "Discarded zebra" }),
            1,
            None,
        );
        add(
            st,
            "FILE0001",
            "attachment",
            json!({ "title": "Loose zebra.pdf" }),
            1,
            None,
        );
        add(
            st,
            "NOTE0009",
            "note",
            json!({ "title": "Zebra thoughts" }),
            1,
            Some(seed_keys::ITEM_LANCET),
        );
        add(
            st,
            "NOTE0010",
            "note",
            json!({ "title": "Zebra waste" }),
            1,
            Some("GONE0001"),
        );
        st.db()
            .execute_batch("UPDATE items SET deleted = 1 WHERE key = 'GONE0001';")
            .unwrap();
        st.set_view(LibraryView::Trash, cx);
        st.reload_all_sync();
        assert!(
            st.items.iter().any(|item| item.key == "GONE0001"),
            "the Trash is on screen"
        );
    });
    let papers = read_all(&state, false, cx);
    assert_eq!(keys(&papers, "zebra", cx), Vec::<String>::new());
    assert!(
        !keys(&papers, "", cx).is_empty(),
        "an empty search offers papers"
    );
    let notes = read_all(&state, true, cx);
    assert_eq!(keys(&notes, "zebra", cx), ["NOTE0009"]);
}

#[gpui::test]
fn names_keys_and_accents_are_found_best_match_first(cx: &mut TestAppContext) {
    let fixture = TempLibraryFixture::seeded("cite-match").unwrap();
    let _env = EnvIsolationGuard::enter(Some(&fixture));
    let state = open_state(&fixture, cx);
    let people = |names: &[&str]| -> Value {
        names
            .iter()
            .map(|name| json!({ "creatorType": "author", "firstName": "A", "lastName": name }))
            .collect()
    };
    state.update(cx, |st, _| {
        let paper = |key: &str, title: &str, names: &[&str], extra: &str| {
            let data = json!({ "title": title, "creators": people(names), "date": "1999", "extra": extra });
            add(st, key, "book", data, 1, None);
        };
        paper("PAPER001", "On the quokkamüller", &["Abe"], "");
        paper("PAPER002", "Third author", &["Abe", "Bell", "Cox", "Quokkamüller"], "");
        paper("PAPER003", "First author", &["Quokkamüller"], "");
        paper("PAPER004", "Key in Extra", &["Abe"], "Citation key: wombat1999");
    });
    let search = read_all(&state, false, cx);
    assert_eq!(
        keys(&search, "QUOKKAMULLER", cx),
        ["PAPER003", "PAPER002", "PAPER001"]
    );
    assert_eq!(keys(&search, "Quokkamüller third 1999", cx), ["PAPER002"]);
    assert_eq!(keys(&search, "wombat1999", cx), ["PAPER004"]);
    assert_eq!(keys(&search, "wombat quokka", cx), Vec::<String>::new());
}

#[gpui::test]
fn papers_of_groups_are_found_after_those_of_the_open_library(cx: &mut TestAppContext) {
    let fixture = TempLibraryFixture::seeded("cite-groups").unwrap();
    let _env = EnvIsolationGuard::enter(Some(&fixture));
    let state = open_state(&fixture, cx);
    state.update(cx, |st, _| {
        add_group(st);
        add(
            st,
            "GROUP001",
            "book",
            json!({ "title": "Okapi atlas" }),
            2,
            None,
        );
        add(
            st,
            "MINE0001",
            "book",
            json!({ "title": "Okapi atlas" }),
            1,
            None,
        );
    });
    let search = read_all(&state, false, cx);
    assert_eq!(keys(&search, "okapi", cx), ["MINE0001", "GROUP001"]);
    search.read_with(cx, |search, _| {
        let find = |cited: &[i64], open| {
            let query = CiteQuery {
                text: "okapi",
                cited_libraries: cited,
                open_library: open,
                limit: 1,
                ..Default::default()
            };
            search.find(&query)[0].item.key.clone()
        };
        assert_eq!(find(&[], 2), "GROUP001", "the group is open");
        assert_eq!(find(&[2], 1), "GROUP001", "the document cites the group");
    });
}

#[gpui::test]
fn refresh_clipboard_updates_a_citation_of_a_group(cx: &mut TestAppContext) {
    let fixture = TempLibraryFixture::seeded("cite-group-refresh").unwrap();
    let _env = EnvIsolationGuard::enter(Some(&fixture));
    let state = open_state(&fixture, cx);
    let copied: Arc<Mutex<String>> = Arc::default();
    state.update(cx, |st, cx| {
        add_group(st);
        let data = json!({ "title": "Okapi atlas", "date": "1999", "citationKey": "okapi1999",
            "creators": [{ "creatorType": "author", "firstName": "A", "lastName": "Okapiman" }] });
        add(st, "GROUP001", "book", data, 2, None);
        st.set_cite_style("apa".into(), cx);
        st.set_rich_clipboard_reader(Arc::new(|| (Some("See [@okapi1999].".into()), None)));
        let to = copied.clone();
        st.set_rich_clipboard_writer(Arc::new(move |plain, _| {
            *to.lock().unwrap() = plain.to_owned();
            true
        }));
        let result = st.refresh_clipboard_citations(None, cx).unwrap();
        assert_eq!((result.citations_found, result.unresolved.len()), (1, 0));
    });
    assert!(
        copied.lock().unwrap().contains("(Okapiman, 1999)"),
        "{}",
        copied.lock().unwrap()
    );
}

#[gpui::test]
fn what_is_read_grows_while_it_is_searched_and_follows_changes(cx: &mut TestAppContext) {
    let fixture = TempLibraryFixture::seeded("cite-loading").unwrap();
    let _env = EnvIsolationGuard::enter(Some(&fixture));
    let state = open_state(&fixture, cx);
    state.update(cx, |st, _| {
        st.db()
            .execute_batch(
                "WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < 2500)
                 INSERT INTO items(key, item_type, title, creators_summary, data, date_added,
                 date_modified) SELECT 'BULK' || i, 'book', 'Filler numbat ' || i, '', '{}',
                 '2021-01-01T00:00:00Z', '2021-01-01T00:00:00Z' FROM n;",
            )
            .unwrap();
    });
    let search = cx.update(|cx| cx.new(|_| CiteSearch::default()));
    search.update(cx, |search, cx| {
        search.keep_ready(&state, false, cx);
        assert!(
            search.is_loading(),
            "a window must not say that nothing was found"
        );
    });
    // The newest papers can be found before the whole library is read.
    while keys(&search, "numbat 2500", cx).is_empty() {
        assert!(cx.executor().tick());
    }
    assert!(search.read_with(cx, |search, _| search.is_loading()));
    cx.run_until_parked();
    assert!(!search.read_with(cx, |search, _| search.is_loading()));
    assert_eq!(keys(&search, "filler numbat", cx).len(), 40);
    let count = search.read_with(cx, |search, _| search.count_in(1));

    state.update(cx, |st, _| {
        add(
            st,
            "LATE0001",
            "book",
            json!({ "title": "Late numbat" }),
            1,
            None,
        );
        st.bump_items_revision();
    });
    search.update(cx, |search, cx| {
        search.keep_ready(&state, false, cx);
        assert_eq!(
            search.count_in(1),
            count,
            "what was read stays until the new list is there"
        );
    });
    cx.run_until_parked();
    assert_eq!(keys(&search, "late numbat", cx), ["LATE0001"]);

    // Another list on screen is no reason to read the library again.
    let revision = search.read_with(cx, |search, _| search.revision());
    state.update(cx, |st, _| st.bump_items_revision());
    search.update(cx, |search, cx| search.keep_ready(&state, false, cx));
    cx.run_until_parked();
    assert_eq!(
        search.read_with(cx, |search, _| search.revision()),
        revision
    );
}

#[gpui::test]
fn the_newest_query_counts_and_the_library_tab_finds_every_paper(cx: &mut TestAppContext) {
    let fixture = TempLibraryFixture::seeded("cite-fast").unwrap();
    let _env = EnvIsolationGuard::enter(Some(&fixture));
    let state = open_state(&fixture, cx);
    state.update(cx, |st, cx| {
        for i in 0..210 {
            add(
                st,
                &format!("FILL{i:04}"),
                "book",
                json!({ "title": format!("Aardvark {i}") }),
                1,
                None,
            );
        }
        add(
            st,
            "LAST0001",
            "book",
            json!({ "title": "Zyzzyva", "citationKey": "zyzzyva" }),
            1,
            None,
        );
        st.set_universal_picker_last_format(UniversalCiteFormat::CitationKey, cx);
        st.open_universal_cite_picker(cx);
    });
    let copied: Arc<Mutex<String>> = Arc::default();
    let to = copied.clone();
    state.update(cx, |st, _| {
        st.set_rich_clipboard_writer(Arc::new(move |plain, _| {
            *to.lock().unwrap() = plain.to_owned();
            true
        }));
    });
    let (view, mut window) = open_window(&state, cx);
    // No pause between the keys, and Enter at once: it takes what was typed last.
    window.simulate_keystrokes("a a r d backspace backspace backspace backspace z y z z enter");
    window.run_until_parked();
    assert_eq!(window.read(|cx| view.read(cx).cluster_len()), 1);
    assert_eq!(*copied.lock().unwrap(), "zyzzyva");

    let tab = window
        .debug_bounds("integration-mode-library")
        .unwrap()
        .center();
    window.simulate_click(tab, Default::default());
    window.run_until_parked();
    window.update(|window, cx| {
        window.focus(&view.read(cx).input_focus_handle(cx), cx);
    });
    window.simulate_input("zyzzyva");
    window.run_until_parked();
    assert!(
        window
            .debug_bounds("integration-library-result-0")
            .is_some()
    );
    assert!(
        window
            .debug_bounds("integration-library-result-1")
            .is_none()
    );
}

/// LibreOffice at the other end of the connection. Gives back the text of the citation.
fn libre_office(port: u16) -> String {
    let mut stream = TcpStream::connect(("127.0.0.1", port)).unwrap();
    stream
        .set_read_timeout(Some(Duration::from_secs(20)))
        .unwrap();
    let send = |stream: &mut TcpStream, id: u32, json: &str| {
        stream.write_all(&id.to_be_bytes()).unwrap();
        stream
            .write_all(&(json.len() as u32).to_be_bytes())
            .unwrap();
        stream.write_all(json.as_bytes()).unwrap();
    };
    send(
        &mut stream,
        0,
        r#"{"command":"addEditCitation","templateVersion":1}"#,
    );
    let prefs = r#"<data data-version="3" zotero-version="6.0"><session id="s"/><style id="http://www.zotero.org/styles/apa" locale="en-US" hasBibliography="1" bibliographyStyleHasBeenSet="0"/><prefs><pref name="fieldType" value="ReferenceMark"/></prefs></data>"#;
    let mut field = json!({ "id": "f1", "code": "TEMP", "text": "{Updating}", "noteType": 0 });
    let mut inserted = false;
    loop {
        let mut head = [0; 8];
        stream.read_exact(&mut head).unwrap();
        let id = u32::from_be_bytes(head[..4].try_into().unwrap());
        let mut body = vec![0; u32::from_be_bytes(head[4..].try_into().unwrap()) as usize];
        stream.read_exact(&mut body).unwrap();
        let message: Value = serde_json::from_slice(&body).unwrap();
        let command = message[0].as_str().unwrap().replace('_', ".");
        let args = &message[1];
        let answer = match command.as_str() {
            "Application.getActiveDocument" => json!([3, "doc1"]),
            "Document.getDocumentData" => prefs.into(),
            "Document.canInsertField" => true.into(),
            "Document.insertField" => {
                inserted = true;
                json!(["f1", "TEMP", 0])
            }
            "Document.getFields" if inserted => json!([["f1"], [field["code"]], [0]]),
            "Document.getFields" => json!([[], [], []]),
            "Document.displayAlert" => panic!("{args}"),
            "Field.setCode" => {
                field["code"] = args[2].clone();
                Value::Null
            }
            "Field.setText" => {
                field["text"] = args[2].clone();
                Value::Null
            }
            "Field.getText" => field["text"].clone(),
            _ => Value::Null,
        };
        send(&mut stream, id, &answer.to_string());
        if command == "Document.complete" {
            return field["text"].as_str().unwrap().to_owned();
        }
    }
}

#[gpui::test]
fn libre_office_gets_a_paper_outside_the_open_collection(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let fixture = TempLibraryFixture::seeded("cite-libre-office").unwrap();
    let _env = EnvIsolationGuard::enter(Some(&fixture));
    let state = open_state(&fixture, cx);
    let port = state.update(cx, |st, cx| {
        st.set_view(LibraryView::Collection(seed_keys::COL_SYSTEMS.into()), cx);
        st.reload_all_sync();
        st.service_status.word_processor_port
    });
    assert_ne!(port, 0);
    let writer = std::thread::spawn(move || libre_office(port));
    let until = Instant::now() + Duration::from_secs(15);
    loop {
        state.update(cx, |st, cx| st.poll_services(cx));
        cx.run_until_parked();
        if state.read_with(cx, |st, _| {
            matches!(st.open_dialog, Some(ActiveDialog::IntegrationDialog(_)))
        }) {
            break;
        }
        assert!(!writer.is_finished() && Instant::now() < until, "no dialog");
        std::thread::sleep(Duration::from_millis(10));
    }
    let (view, mut window) = open_window(&state, cx);
    window.simulate_input("patel2026foundation");
    window.run_until_parked();
    press(&mut window, "enter");
    assert_eq!(window.read(|cx| view.read(cx).cluster_len()), 1);
    press(&mut window, "enter");
    let text = writer.join().unwrap();
    assert!(text.contains("Patel"), "{text}");
}
