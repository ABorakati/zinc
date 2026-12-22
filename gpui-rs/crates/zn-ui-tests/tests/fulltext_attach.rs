//! Find Full Text UI tests using a throwaway library and loopback HTTP.

use std::io::{BufRead, BufReader, Write};
use std::net::TcpListener;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use gpui::{AppContext as _, Entity, TestAppContext};
use serde_json::json;
use zn_base::traits::SqlBackend;
use zn_db::db::items::{CreateItemOptions, create_item, get_item_detail};
use zn_db::db::libraries::{GroupInfo, USER_LIBRARY, library_of_item, upsert_group_library};
use zn_http_fetch::FullTextMatch;
use zn_ui_list::item_context_menu;
use zn_ui_state::{AppState, MenuAction, PopupMenuItem, ToastKind};
use zn_test_fixtures::{EnvIsolationGuard, TempLibraryFixture};

fn small_pdf() -> Vec<u8> {
    let mut pdf = b"%PDF-1.4\n".to_vec();
    let catalog = pdf.len();
    pdf.extend_from_slice(b"1 0 obj\n<< /Type /Catalog /Pages 2 0 R >>\nendobj\n");
    let pages = pdf.len();
    pdf.extend_from_slice(b"2 0 obj\n<< /Type /Pages /Kids [3 0 R] /Count 1 >>\nendobj\n");
    let page = pdf.len();
    pdf.extend_from_slice(b"3 0 obj\n<< /Type /Page /Parent 2 0 R /MediaBox [0 0 72 72] /Resources << >> >>\nendobj\n");
    let xref = pdf.len();
    write!(pdf, "xref\n0 4\n0000000000 65535 f \n{catalog:010} 00000 n \n{pages:010} 00000 n \n{page:010} 00000 n \ntrailer\n<< /Size 4 /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n").unwrap();
    pdf
}

fn serve_downloads(count: usize) -> (String, JoinHandle<Vec<String>>) {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind local HTTP server");
    let base = format!("http://{}", listener.local_addr().unwrap());
    listener.set_nonblocking(true).unwrap();
    let server = thread::spawn(move || {
        let pdf = small_pdf();
        let mut paths = Vec::with_capacity(count);
        for _ in 0..count {
            let deadline = Instant::now() + Duration::from_secs(5);
            let mut stream = loop {
                match listener.accept() {
                    Ok((stream, _)) => break stream,
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                        assert!(
                            Instant::now() < deadline,
                            "download did not reach the server"
                        );
                        thread::sleep(Duration::from_millis(1));
                    }
                    Err(e) => panic!("could not accept connection: {e}"),
                }
            };
            stream.set_nonblocking(false).unwrap();
            stream
                .set_read_timeout(Some(Duration::from_secs(2)))
                .unwrap();
            let mut reader = BufReader::new(&mut stream);
            let mut line = String::new();
            reader.read_line(&mut line).unwrap();
            let path = line.split_whitespace().nth(1).unwrap().to_owned();
            loop {
                line.clear();
                assert!(
                    reader.read_line(&mut line).unwrap() > 0,
                    "incomplete request"
                );
                if line == "\r\n" {
                    break;
                }
            }
            let body = match path.as_str() {
                "/pdf" => pdf.as_slice(),
                "/html" => b"<html>Access denied</html>",
                _ => panic!("unexpected download path {path}"),
            };
            // Deliberately claim the HTML is a PDF. Only the body should decide.
            write!(stream, "HTTP/1.1 200 OK\r\nContent-Type: application/pdf\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", body.len()).unwrap();
            stream.write_all(body).unwrap();
            paths.push(path);
        }
        paths
    });
    (base, server)
}

fn seed_article(db: &dyn SqlBackend, library_id: i64, url: &str) -> String {
    let item = json!({"itemType": "journalArticle", "title": "Test Article", "url": url});
    let detail = create_item(
        db,
        item.as_object().unwrap(),
        Some(library_id),
        CreateItemOptions::default(),
    )
    .expect("create article");
    detail.data["key"].as_str().unwrap().to_owned()
}

fn open_state(
    cx: &mut TestAppContext,
    fixture: &TempLibraryFixture,
) -> (Entity<AppState>, Arc<AtomicUsize>) {
    let mut state = AppState::open(Some(fixture.db_path_str().unwrap().to_owned()), false).unwrap();
    let lookup_count = Arc::new(AtomicUsize::new(0));
    let count = lookup_count.clone();
    state.fulltext_pdf_finder = Some(Arc::new(move |_, _, url| {
        count.fetch_add(1, Ordering::Relaxed);
        Ok(FullTextMatch {
            pdf_url: url.map(str::to_owned),
            ..FullTextMatch::default()
        })
    }));
    (cx.update(|cx| cx.new(|_| state)), lookup_count)
}

fn assert_stored_pdf(fixture: &TempLibraryFixture, parent: &str, library_id: i64) {
    let db = fixture.open_db().unwrap();
    let parent_detail = get_item_detail(&db, parent).unwrap().unwrap();
    assert_eq!(parent_detail.children.len(), 1);
    let child_key = &parent_detail.children[0].key;
    let attachment = get_item_detail(&db, child_key).unwrap().unwrap();
    assert_eq!(attachment.data["parentItem"].as_str(), Some(parent));
    assert_eq!(attachment.data["title"], "Full Text PDF");
    assert_eq!(attachment.data["linkMode"], "imported_url");
    assert_eq!(attachment.data["contentType"], "application/pdf");
    assert_eq!(library_of_item(&db, child_key).unwrap(), Some(library_id));
    let path = fixture.dir.join("storage").join(child_key).join(
        attachment.data["filename"]
            .as_str()
            .expect("stored filename"),
    );
    assert_eq!(
        std::fs::read(path).expect("stored PDF on disk"),
        small_pdf()
    );
}

#[gpui::test]
fn stores_a_pdf_and_skips_the_second_lookup(cx: &mut TestAppContext) {
    let fixture = TempLibraryFixture::empty("find-fulltext").unwrap();
    let _env = EnvIsolationGuard::enter(Some(&fixture));
    let (base, server) = serve_downloads(1);
    let key = seed_article(
        &fixture.open_db().unwrap(),
        USER_LIBRARY,
        &format!("{base}/pdf"),
    );
    let (state, lookups) = open_state(cx, &fixture);
    state.update(cx, |st, cx| {
        let row = st.items.iter().position(|item| item.key == key).unwrap();
        st.select_item(key.clone(), row, false, false, cx);
        st.toggle_item_children(&key, cx);
        st.find_full_text_for_item(&key, cx);
    });
    cx.run_until_parked();
    assert_eq!(server.join().unwrap(), ["/pdf"]);
    assert_stored_pdf(&fixture, &key, USER_LIBRARY);
    cx.read(|cx| {
        let st = state.read(cx);
        assert_eq!(st.toasts.last().unwrap().title, "PDF added");
        assert_eq!(st.selected_detail.as_ref().unwrap().children.len(), 1);
        assert_eq!(st.item_children[&key].len(), 1);
    });

    state.update(cx, |st, cx| st.find_full_text_for_item(&key, cx));
    cx.run_until_parked();
    assert_eq!(lookups.load(Ordering::Relaxed), 1);
    assert_stored_pdf(&fixture, &key, USER_LIBRARY);
    cx.read(|cx| {
        assert_eq!(
            state.read(cx).toasts.last().unwrap().title,
            "This item already has a PDF attachment"
        );
    });
}

#[gpui::test]
fn batches_list_selection_and_rejects_a_non_pdf_response(cx: &mut TestAppContext) {
    let fixture = TempLibraryFixture::empty("find-fulltext-batch").unwrap();
    let _env = EnvIsolationGuard::enter(Some(&fixture));
    let (base, server) = serve_downloads(2);
    let db = fixture.open_db().unwrap();
    let pdf_key = seed_article(&db, USER_LIBRARY, &format!("{base}/pdf"));
    let html_key = seed_article(&db, USER_LIBRARY, &format!("{base}/html"));
    let (state, _) = open_state(cx, &fixture);
    let initial_toasts = state.update(cx, |st, cx| {
        st.selected_keys = vec![pdf_key.clone(), html_key.clone()];
        let clicked = st.items.iter().find(|item| item.key == pdf_key).unwrap();
        let action = item_context_menu(st, clicked)
            .into_iter()
            .find_map(|entry| match entry {
                PopupMenuItem::Action {
                    action: action @ MenuAction::FindFullText(_),
                    ..
                } => Some(action),
                _ => None,
            })
            .expect("Find Full Text menu action");
        let initial_toasts = st.toasts.len();
        st.run_menu_action(action, cx);
        initial_toasts
    });
    cx.run_until_parked();
    assert_eq!(server.join().unwrap(), ["/pdf", "/html"]);
    assert_stored_pdf(&fixture, &pdf_key, USER_LIBRARY);
    assert!(
        get_item_detail(&db, &html_key)
            .unwrap()
            .unwrap()
            .children
            .is_empty()
    );
    cx.read(|cx| {
        let toasts = &state.read(cx).toasts;
        assert_eq!(toasts.len(), initial_toasts + 1);
        let summary = toasts.last().unwrap();
        assert_eq!(summary.title, "Added PDFs to 1 of 2 items");
        assert_eq!(
            summary.description.as_deref(),
            Some("The downloaded file is not a PDF")
        );
    });
}

#[gpui::test]
fn quiet_lookup_uses_the_parent_group_and_respects_read_only_groups(cx: &mut TestAppContext) {
    let fixture = TempLibraryFixture::empty("find-fulltext-group").unwrap();
    let _env = EnvIsolationGuard::enter(Some(&fixture));
    let (base, server) = serve_downloads(1);
    let db = fixture.open_db().unwrap();
    let url = format!("{base}/pdf");
    let mut group = GroupInfo {
        group_id: 123,
        name: "Editable group".into(),
        editable: true,
        files_editable: true,
        version: 1,
    };
    let editable = upsert_group_library(&db, &group).unwrap().id;
    let editable_key = seed_article(&db, editable, &url);
    group.group_id += 1;
    group.name = "Read-only group".into();
    let read_only = upsert_group_library(&db, &group).unwrap().id;
    let read_only_key = seed_article(&db, read_only, &url);
    group.editable = false;
    group.files_editable = false;
    upsert_group_library(&db, &group).unwrap();

    let (state, lookups) = open_state(cx, &fixture);
    let initial_toasts = state.update(cx, |st, cx| {
        st.library_id = read_only;
        let initial = st.toasts.len();
        st.find_and_attach_pdf_quiet(editable_key.clone(), cx);
        st.find_and_attach_pdf_quiet(read_only_key.clone(), cx);
        initial
    });
    cx.run_until_parked();
    assert_eq!(server.join().unwrap(), ["/pdf"]);
    assert_stored_pdf(&fixture, &editable_key, editable);
    assert!(
        get_item_detail(&db, &read_only_key)
            .unwrap()
            .unwrap()
            .children
            .is_empty()
    );
    assert_eq!(lookups.load(Ordering::Relaxed), 1);
    cx.read(|cx| assert_eq!(state.read(cx).toasts.len(), initial_toasts));

    state.update(cx, |st, cx| st.find_full_text_for_item(&read_only_key, cx));
    cx.read(|cx| {
        let st = state.read(cx);
        let toast = st.toasts.last().unwrap();
        assert_eq!(toast.title, "This group library is read-only.");
        assert_eq!(toast.kind, ToastKind::Error);
    });
}
