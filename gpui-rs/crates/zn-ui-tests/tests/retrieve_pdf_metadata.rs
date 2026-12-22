//! Headless UI tests for "Retrieve Metadata for PDF":
//!
//! * the item list context menu and item-pane "..." menu show "Retrieve Metadata for PDF"
//!   only for standalone PDF attachments (not regular items, non-PDF files, or child PDFs);
//! * selecting multiple standalone PDFs runs identifier extraction and metadata lookup off the
//!   UI thread against a mock HTTP test double, creates parent items in the same library and
//!   collections, moves the PDFs under their new parents, and reports plain-language results.
//!
//! Every test runs against an isolated throwaway SQLite library and never touches
//! `data/library.sqlite`.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

use gpui::{
    AppContext as _, Entity, IntoElement, Modifiers, MouseButton, TestAppContext,
    VisualTestContext, point, px, size,
};
use serde_json::{Value, json};
use zn_base::error::CoreResult;
use zn_base::traits::{HttpBackend, HttpRequest, HttpResponse, SqlBackend, SqlValue};
use zn_db::db::collections::{CreateCollectionOptions, add_items_to_collection, create_collection};
use zn_db::db::items::get_item_detail;
use zn_db::db::libraries::USER_LIBRARY;
use zn_ui_itempane::ItemPaneView;
use zn_ui_list::item_context_menu;
use zn_ui_state::{AppState, MenuAction, PopupMenuItem, ToastKind};
use zn_test_fixtures::{EnvIsolationGuard, TempLibraryFixture};

const COL_KEY: &str = "COLMETA1";
const REG_KEY: &str = "REGMETA1";
const CHILD_PDF_KEY: &str = "CHLPDF01";
const STANDALONE_DOI_KEY: &str = "PDFDOI01";
const STANDALONE_ISBN_KEY: &str = "PDFISBN1";
const STANDALONE_NONE_KEY: &str = "PDFNONE1";
const STANDALONE_PNG_KEY: &str = "PNGFILE1";

struct MockMetadataHttp;

impl HttpBackend for MockMetadataHttp {
    fn send(&self, req: HttpRequest) -> CoreResult<HttpResponse> {
        let ok_json = |val: Value| -> CoreResult<HttpResponse> {
            Ok(HttpResponse {
                status: 200,
                headers: BTreeMap::new(),
                body: serde_json::to_vec(&val).unwrap(),
            })
        };
        if req.url.contains("api.crossref.org/works/10.1038%2Fs41586-021-03819-2")
            || req.url.contains("api.crossref.org/works/10.1038/s41586-021-03819-2")
        {
            ok_json(json!({
                "message": {
                    "type": "journal-article",
                    "DOI": "10.1038/s41586-021-03819-2",
                    "title": ["Highly accurate protein structure prediction with AlphaFold"],
                    "author": [{ "given": "John", "family": "Jumper" }],
                    "container-title": ["Nature"],
                    "issued": { "date-parts": [[2021, 7, 15]] }
                }
            }))
        } else if req.url.contains("openlibrary.org") && req.url.contains("9780134685991") {
            ok_json(json!({
                "ISBN:9780134685991": {
                    "title": "Effective Java",
                    "authors": [{ "name": "Joshua Bloch" }],
                    "publishers": [{ "name": "Addison-Wesley" }],
                    "publish_date": "2018",
                    "number_of_pages": 412
                }
            }))
        } else {
            Ok(HttpResponse {
                status: 404,
                headers: BTreeMap::new(),
                body: b"not found".to_vec(),
            })
        }
    }
}

fn text(s: &str) -> SqlValue {
    SqlValue::Text(s.to_owned())
}

fn seed_regular_item(db: &dyn SqlBackend, key: &str, title: &str) {
    let now = "2026-01-01T00:00:00Z";
    let data = json!({
        "key": key,
        "itemType": "journalArticle",
        "title": title,
        "DOI": "10.1000/existing"
    })
    .to_string();
    db.execute(
        "INSERT INTO items(key, item_type, parent_key, title, creators_summary, year, publication, data, date_added, date_modified, deleted, library_id)
         VALUES(?, 'journalArticle', NULL, ?, 'Smith J', 2024, 'Nature', ?, ?, ?, 0, ?)",
        &[
            text(key),
            text(title),
            text(&data),
            text(now),
            text(now),
            SqlValue::Integer(USER_LIBRARY),
        ],
    )
    .expect("insert regular item");
}

fn seed_attachment(
    db: &dyn SqlBackend,
    key: &str,
    parent_key: Option<&str>,
    title: &str,
    content_type: &str,
    filename: &str,
    fulltext: Option<&str>,
) {
    let now = "2026-01-02T00:00:00Z";
    let mut obj = json!({
        "key": key,
        "itemType": "attachment",
        "title": title,
        "linkMode": "imported_file",
        "contentType": content_type,
        "filename": filename
    });
    if let Some(pk) = parent_key {
        obj["parentItem"] = json!(pk);
    }
    db.execute(
        "INSERT INTO items(key, item_type, parent_key, title, creators_summary, year, publication, data, date_added, date_modified, deleted, library_id)
         VALUES(?, 'attachment', ?, ?, '', NULL, NULL, ?, ?, ?, 0, ?)",
        &[
            text(key),
            parent_key.map(text).unwrap_or(SqlValue::Null),
            text(title),
            text(&obj.to_string()),
            text(now),
            text(now),
            SqlValue::Integer(USER_LIBRARY),
        ],
    )
    .expect("insert attachment item");
    db.execute(
        "INSERT INTO attachments(item_key, link_mode, content_type, path, url)
         VALUES(?, 'imported_file', ?, ?, NULL)",
        &[text(key), text(content_type), text(filename)],
    )
    .expect("insert attachment row");
    if let Some(ft) = fulltext {
        db.execute(
            "INSERT INTO fulltext(attachment_key, content, source, indexed_at)
             VALUES(?, ?, 'test', ?)",
            &[text(key), text(ft), text(now)],
        )
        .expect("insert fulltext");
    }
}

fn menu_labels(items: &[PopupMenuItem]) -> Vec<String> {
    items
        .iter()
        .filter_map(|it| match it {
            PopupMenuItem::Action { label, .. } => Some(label.clone()),
            _ => None,
        })
        .collect()
}

fn find_menu_action(items: &[PopupMenuItem], wanted: &str) -> Option<MenuAction> {
    items.iter().find_map(|it| match it {
        PopupMenuItem::Action { label, action, .. } if label == wanted => Some(action.clone()),
        _ => None,
    })
}

fn wait_for_pdf_metadata_done(vcx: &mut VisualTestContext, state: &Entity<AppState>) {
    for _ in 0..40 {
        vcx.executor().advance_clock(Duration::from_millis(25));
        vcx.run_until_parked();
        let active = vcx.read(|cx| state.read(cx).pdf_metadata_progress.active);
        if !active {
            return;
        }
    }
    panic!("PDF metadata retrieval job did not finish");
}

#[gpui::test]
fn context_menu_and_item_pane_show_retrieve_metadata_only_for_standalone_pdfs(
    cx: &mut TestAppContext,
) {
    let fixture = TempLibraryFixture::empty("retrieve-meta-menu").expect("empty fixture");
    {
        let db = fixture.open_db().expect("open db");
        seed_regular_item(&db, REG_KEY, "Regular Article");
        seed_attachment(
            &db,
            CHILD_PDF_KEY,
            Some(REG_KEY),
            "Attached Paper.pdf",
            "application/pdf",
            "attached.pdf",
            None,
        );
        seed_attachment(
            &db,
            STANDALONE_DOI_KEY,
            None,
            "Standalone Paper.pdf",
            "application/pdf",
            "standalone.pdf",
            Some("DOI: 10.1038/s41586-021-03819-2"),
        );
        seed_attachment(
            &db,
            STANDALONE_PNG_KEY,
            None,
            "Diagram.png",
            "image/png",
            "diagram.png",
            None,
        );
    }

    let _env = EnvIsolationGuard::enter(Some(&fixture));
    let app_state =
        AppState::open(Some(fixture.db_path_str().unwrap().to_owned()), false).expect("open");
    cx.update(|cx| cx.set_global(app_state.build_theme_tokens()));
    let state = cx.update(|cx| cx.new(|_| app_state));
    let st_for_pane = state.clone();
    let (pane, vcx) = cx.add_window_view(move |_, cx| ItemPaneView::new(st_for_pane, cx));

    // 1. Item list context menu checks.
    vcx.read(|cx| {
        let st = state.read(cx);
        assert!(st.is_retrievable_pdf_attachment(STANDALONE_DOI_KEY));
        assert!(!st.is_retrievable_pdf_attachment(CHILD_PDF_KEY));
        assert!(!st.is_retrievable_pdf_attachment(REG_KEY));
        assert!(!st.is_retrievable_pdf_attachment(STANDALONE_PNG_KEY));

        let pdf_item = st
            .items
            .iter()
            .find(|i| i.key == STANDALONE_DOI_KEY)
            .expect("standalone PDF listed");
        let pdf_menu = item_context_menu(st, pdf_item);
        assert!(
            menu_labels(&pdf_menu)
                .iter()
                .any(|l| l == "Retrieve Metadata for PDF"),
            "standalone PDF context menu must offer Retrieve Metadata for PDF"
        );
        assert!(matches!(
            find_menu_action(&pdf_menu, "Retrieve Metadata for PDF"),
            Some(MenuAction::RetrieveMetadataForPdf(ref keys)) if keys == &vec![STANDALONE_DOI_KEY.to_owned()]
        ));

        let reg_item = st
            .items
            .iter()
            .find(|i| i.key == REG_KEY)
            .expect("regular item listed");
        let reg_menu = item_context_menu(st, reg_item);
        assert!(
            !menu_labels(&reg_menu)
                .iter()
                .any(|l| l == "Retrieve Metadata for PDF"),
            "regular item context menu must not offer Retrieve Metadata for PDF"
        );

        let png_item = st
            .items
            .iter()
            .find(|i| i.key == STANDALONE_PNG_KEY)
            .expect("standalone PNG listed");
        let png_menu = item_context_menu(st, png_item);
        assert!(
            !menu_labels(&png_menu)
                .iter()
                .any(|l| l == "Retrieve Metadata for PDF"),
            "non-PDF attachment context menu must not offer Retrieve Metadata for PDF"
        );
    });

    // 2. Item pane "..." menu checks for standalone PDF vs regular item.
    let click_more = |vcx: &mut VisualTestContext, pane: &Entity<ItemPaneView>, state: &Entity<AppState>, key: &str| {
        let key_owned = key.to_owned();
        state.update(vcx, |s, cx| {
            let idx = s.items.iter().position(|it| it.key == key_owned).unwrap_or(0);
            s.select_item(key_owned, idx, false, false, cx);
            s.close_menu(cx);
        });
        for _ in 0..2 {
            let p = pane.clone();
            vcx.draw(point(px(0.), px(0.)), size(px(420.), px(700.)), move |_, _| {
                p.into_element()
            });
            vcx.run_until_parked();
        }
        let bounds = vcx.read(|cx| pane.read(cx).test_action_row_bounds());
        let last = bounds.last().expect("action row bounds measured");
        let more_center = point(last.right() - px(15.), last.center().y);
        vcx.simulate_mouse_down(more_center, MouseButton::Left, Modifiers::default());
        vcx.run_until_parked();
        vcx.read(|cx| {
            state
                .read(cx)
                .open_menu
                .as_ref()
                .map(|m| menu_labels(&m.items))
                .unwrap_or_default()
        })
    };

    let pdf_more_labels = click_more(vcx, &pane, &state, STANDALONE_DOI_KEY);
    assert!(
        pdf_more_labels.iter().any(|l| l == "Retrieve Metadata for PDF"),
        "item pane ... menu must offer Retrieve Metadata for PDF for standalone PDF, got {pdf_more_labels:?}"
    );

    let reg_more_labels = click_more(vcx, &pane, &state, REG_KEY);
    assert!(
        !reg_more_labels.iter().any(|l| l == "Retrieve Metadata for PDF"),
        "item pane ... menu must not offer Retrieve Metadata for PDF for a regular item, got {reg_more_labels:?}"
    );
}

#[gpui::test]
fn retrieve_metadata_for_selected_pdfs_creates_parents_and_reports_results(
    cx: &mut TestAppContext,
) {
    let fixture = TempLibraryFixture::empty("retrieve-meta-batch").expect("empty fixture");
    {
        let db = fixture.open_db().expect("open db");
        create_collection(
            &db,
            "Cardiology",
            None,
            None,
            CreateCollectionOptions {
                key: Some(COL_KEY.to_owned()),
                ..Default::default()
            },
        )
        .expect("create collection");
        seed_attachment(
            &db,
            STANDALONE_DOI_KEY,
            None,
            "alphafold.pdf",
            "application/pdf",
            "alphafold.pdf",
            Some("Article\ndoi: 10.1038/\ns41586-021-03819-2."),
        );
        seed_attachment(
            &db,
            STANDALONE_ISBN_KEY,
            None,
            "effective-java.pdf",
            "application/pdf",
            "effective-java.pdf",
            Some("Effective Java\nISBN-13: 978-0-13-468599-1"),
        );
        seed_attachment(
            &db,
            STANDALONE_NONE_KEY,
            None,
            "notes-scan.pdf",
            "application/pdf",
            "notes-scan.pdf",
            Some("Lab meeting notes without any scholarly identifier."),
        );
        add_items_to_collection(
            &db,
            COL_KEY,
            &[
                STANDALONE_DOI_KEY.to_owned(),
                STANDALONE_ISBN_KEY.to_owned(),
                STANDALONE_NONE_KEY.to_owned(),
            ],
        )
        .expect("add PDFs to collection");
    }

    let _env = EnvIsolationGuard::enter(Some(&fixture));
    let mut app_state =
        AppState::open(Some(fixture.db_path_str().unwrap().to_owned()), false).expect("open");
    app_state.metadata_http_hook = Some(Arc::new(MockMetadataHttp));
    cx.update(|cx| cx.set_global(app_state.build_theme_tokens()));
    let state = cx.update(|cx| cx.new(|_| app_state));
    let st_for_pane = state.clone();
    let (_pane, vcx) = cx.add_window_view(move |_, cx| ItemPaneView::new(st_for_pane, cx));

    // Select all 3 standalone PDFs and invoke the menu action built by item_context_menu.
    let action = state.update(vcx, |st, _| {
        st.selected_keys = vec![
            STANDALONE_DOI_KEY.to_owned(),
            STANDALONE_ISBN_KEY.to_owned(),
            STANDALONE_NONE_KEY.to_owned(),
        ];
        st.primary_selected = Some(STANDALONE_DOI_KEY.to_owned());
        let clicked = st
            .items
            .iter()
            .find(|i| i.key == STANDALONE_DOI_KEY)
            .expect("first PDF listed")
            .clone();
        let menu = item_context_menu(st, &clicked);
        find_menu_action(&menu, "Retrieve Metadata for PDF")
            .expect("Retrieve Metadata for PDF action present")
    });
    assert!(matches!(
        &action,
        MenuAction::RetrieveMetadataForPdf(keys) if keys.len() == 3
    ));

    state.update(vcx, |st, cx| st.run_menu_action(action, cx));
    wait_for_pdf_metadata_done(vcx, &state);

    // Check progress and plain-language summary toast.
    vcx.read(|cx| {
        let st = state.read(cx);
        assert!(!st.pdf_metadata_progress.active);
        assert_eq!(st.pdf_metadata_progress.total, 3);
        assert_eq!(st.pdf_metadata_progress.completed, 3);
        assert_eq!(st.pdf_metadata_progress.found, 2);
        assert_eq!(st.pdf_metadata_progress.failed, 1);

        let last_toast = st.toasts.last().expect("result toast shown");
        assert_eq!(last_toast.title, "Found metadata for 2 of 3 PDFs");
        assert_eq!(
            last_toast.description.as_deref(),
            Some("No DOI or ISBN found in this PDF")
        );
        assert_eq!(last_toast.kind, ToastKind::Success);
    });

    // Verify DB state: two new parents in same library & collection, attachments reparented.
    let db = fixture.open_db().expect("reopen db");
    let doi_att = get_item_detail(&db, STANDALONE_DOI_KEY)
        .expect("query doi att")
        .expect("doi att exists");
    let doi_parent_key = doi_att.data["parentItem"]
        .as_str()
        .expect("DOI PDF moved under parent");
    assert!(doi_att.collections.is_empty());
    let doi_parent = get_item_detail(&db, doi_parent_key)
        .expect("query doi parent")
        .expect("doi parent exists");
    assert_eq!(doi_parent.data["itemType"], "journalArticle");
    assert_eq!(
        doi_parent.data["title"],
        "Highly accurate protein structure prediction with AlphaFold"
    );
    assert_eq!(doi_parent.collections, vec![COL_KEY]);

    let isbn_att = get_item_detail(&db, STANDALONE_ISBN_KEY)
        .expect("query isbn att")
        .expect("isbn att exists");
    let isbn_parent_key = isbn_att.data["parentItem"]
        .as_str()
        .expect("ISBN PDF moved under parent");
    assert!(isbn_att.collections.is_empty());
    let isbn_parent = get_item_detail(&db, isbn_parent_key)
        .expect("query isbn parent")
        .expect("isbn parent exists");
    assert_eq!(isbn_parent.data["itemType"], "book");
    assert_eq!(isbn_parent.data["title"], "Effective Java");
    assert_eq!(isbn_parent.collections, vec![COL_KEY]);

    let none_att = get_item_detail(&db, STANDALONE_NONE_KEY)
        .expect("query none att")
        .expect("none att exists");
    assert!(
        none_att.data.get("parentItem").and_then(Value::as_str).is_none(),
        "PDF without identifier remains standalone"
    );

    // Single-PDF failure message check.
    state.update(vcx, |st, cx| {
        st.run_menu_action(
            MenuAction::RetrieveMetadataForPdf(vec![STANDALONE_NONE_KEY.to_owned()]),
            cx,
        );
    });
    wait_for_pdf_metadata_done(vcx, &state);
    vcx.read(|cx| {
        let st = state.read(cx);
        let last_toast = st.toasts.last().expect("failure toast shown");
        assert_eq!(last_toast.title, "No DOI or ISBN found in this PDF");
    });
}
