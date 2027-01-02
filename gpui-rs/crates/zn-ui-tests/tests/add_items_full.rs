//! Headless tests for the add-item workflows around the lookups: the question when an item is already in
//! the library, the chooser for a lookup that returns several items, attachments a web page offers,
//! "Duplicate Item", "Create Parent Item", and Retrieve Metadata reusing an item that matches.
//! Every test runs against a throwaway SQLite library, never `data/library.sqlite`.

use std::collections::BTreeMap;
use std::io::Write as _;
use std::sync::Arc;
use std::time::Duration;

use gpui::{
    point, px, size, AppContext as _, Entity, IntoElement, TestAppContext, VisualTestContext,
};
use serde_json::{json, Map, Value};
use zn_base::error::CoreResult;
use zn_base::traits::{HttpBackend, HttpRequest, HttpResponse, SqlBackend, SqlValue};
use zn_db::db::collections::{add_items_to_collection, create_collection, CreateCollectionOptions};
use zn_db::db::items::{create_item, get_item_detail, CreateItemOptions};
use zn_db::db::libraries::USER_LIBRARY;
use zn_ui_chrome::OverlayHostView;
use zn_ui_list::item_context_menu;
use zn_ui_state::{
    AddItemsDialog, AddItemsPrompt, AppState, DuplicateChoice, MenuAction, PopupMenuItem, ToastKind,
};
use zn_test_fixtures::{EnvIsolationGuard, TempLibraryFixture};

const ALPHA_DOI: &str = "10.1000/alpha-paper";
const BETA_ISBN: &str = "9780134685991";
const GAMMA_ISBN: &str = "9780321125217";
const ALPHAFOLD_DOI: &str = "10.1038/s41586-021-03819-2";
const ALPHAFOLD_TITLE: &str = "Highly accurate protein structure prediction with AlphaFold";

type ItemData = Map<String, Value>;

/// A PDF the app can open: a catalog, one empty page and a cross-reference table.
fn small_pdf() -> Vec<u8> {
    let mut pdf = b"%PDF-1.4\n".to_vec();
    let catalog = pdf.len();
    pdf.extend_from_slice(b"1 0 obj\n<< /Type /Catalog /Pages 2 0 R >>\nendobj\n");
    let pages = pdf.len();
    pdf.extend_from_slice(b"2 0 obj\n<< /Type /Pages /Kids [3 0 R] /Count 1 >>\nendobj\n");
    let page = pdf.len();
    pdf.extend_from_slice(
        b"3 0 obj\n<< /Type /Page /Parent 2 0 R /MediaBox [0 0 72 72] /Resources << >> >>\nendobj\n",
    );
    let xref = pdf.len();
    write!(
        pdf,
        "xref\n0 4\n0000000000 65535 f \n{catalog:010} 00000 n \n{pages:010} 00000 n \n{page:010} 00000 n \ntrailer\n<< /Size 4 /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n"
    )
    .unwrap();
    pdf
}

/// Crossref for one DOI, and one downloadable PDF; every other address is not found.
struct MockWeb;

impl HttpBackend for MockWeb {
    fn send(&self, req: HttpRequest) -> CoreResult<HttpResponse> {
        let ok = |body: Vec<u8>| {
            Ok(HttpResponse {
                status: 200,
                headers: BTreeMap::new(),
                body,
            })
        };
        if req
            .url
            .contains("api.crossref.org/works/10.1038/s41586-021-03819-2")
            || req
                .url
                .contains("api.crossref.org/works/10.1038%2Fs41586-021-03819-2")
        {
            ok(serde_json::to_vec(&json!({
                "message": {
                    "type": "journal-article",
                    "DOI": ALPHAFOLD_DOI,
                    "title": [ALPHAFOLD_TITLE],
                    "author": [{ "given": "John", "family": "Jumper" }],
                    "container-title": ["Nature"],
                    "issued": { "date-parts": [[2021, 7, 15]] }
                }
            }))
            .unwrap())
        } else if req.url == "https://example.org/files/one.pdf" {
            ok(small_pdf())
        } else {
            Ok(HttpResponse {
                status: 404,
                headers: BTreeMap::new(),
                body: b"not found".to_vec(),
            })
        }
    }
}

fn item(value: Value) -> ItemData {
    value.as_object().expect("a JSON object").clone()
}

fn journal(title: &str, doi: &str) -> ItemData {
    item(json!({ "itemType": "journalArticle", "title": title, "DOI": doi }))
}

fn book(title: &str, isbn: &str) -> ItemData {
    item(json!({ "itemType": "book", "title": title, "ISBN": isbn }))
}

fn put(db: &dyn SqlBackend, key: &str, value: Value) {
    create_item(
        db,
        value.as_object().expect("a JSON object"),
        None,
        CreateItemOptions {
            key: Some(key.to_owned()),
            ..Default::default()
        },
    )
    .expect("seed an item");
}

fn text(s: &str) -> SqlValue {
    SqlValue::Text(s.to_owned())
}

/// A standalone PDF whose extracted text is already stored (so no file is read).
fn put_pdf(db: &dyn SqlBackend, key: &str, fulltext: &str) {
    let now = "2026-01-02T00:00:00Z";
    let data = json!({
        "key": key, "itemType": "attachment", "title": "paper.pdf", "linkMode": "imported_file",
        "contentType": "application/pdf", "filename": "paper.pdf"
    });
    db.execute(
        "INSERT INTO items(key, item_type, parent_key, title, creators_summary, year, publication, data, date_added, date_modified, deleted, library_id)
         VALUES(?, 'attachment', NULL, 'paper.pdf', '', NULL, NULL, ?, ?, ?, 0, ?)",
        &[text(key), text(&data.to_string()), text(now), text(now), SqlValue::Integer(USER_LIBRARY)],
    )
    .expect("insert the PDF item");
    db.execute(
        "INSERT INTO attachments(item_key, link_mode, content_type, path, url)
         VALUES(?, 'imported_file', 'application/pdf', 'paper.pdf', NULL)",
        &[text(key)],
    )
    .expect("insert the PDF row");
    db.execute(
        "INSERT INTO fulltext(attachment_key, content, source, indexed_at) VALUES(?, ?, 'test', ?)",
        &[text(key), text(fulltext), text(now)],
    )
    .expect("insert the PDF text");
}

fn collection(db: &dyn SqlBackend, key: &str, name: &str) {
    create_collection(
        db,
        name,
        None,
        None,
        CreateCollectionOptions {
            key: Some(key.to_owned()),
            ..Default::default()
        },
    )
    .expect("create a collection");
}

struct Rig<'a> {
    cx: &'a mut VisualTestContext,
    state: Entity<AppState>,
    overlay: Entity<OverlayHostView>,
    fixture: TempLibraryFixture,
    _env: EnvIsolationGuard,
}

/// A library seeded by `seed`, the app state with an optional stand-in web client, and the overlay in a window.
fn rig<'a>(
    cx: &'a mut TestAppContext,
    label: &str,
    web: bool,
    seed: impl FnOnce(&dyn SqlBackend),
) -> Rig<'a> {
    let fixture = TempLibraryFixture::empty(label).expect("empty fixture");
    {
        let db = fixture.open_db().expect("open db");
        seed(&db);
    }
    let env = EnvIsolationGuard::enter(Some(&fixture));
    let mut app = AppState::open(Some(fixture.db_path_str().unwrap().to_owned()), false)
        .expect("open library");
    app.auto_attach_pdfs = false;
    if web {
        app.metadata_http_hook = Some(Arc::new(MockWeb));
    }
    cx.update(|cx| cx.set_global(app.build_theme_tokens()));
    let state = cx.update(|cx| cx.new(|_| app));
    let st = state.clone();
    let (overlay, vcx) = cx.add_window_view(move |_, cx| OverlayHostView::new(st, cx));
    Rig {
        cx: vcx,
        state,
        overlay,
        fixture,
        _env: env,
    }
}

impl Rig<'_> {
    fn settle(&mut self, rounds: usize) {
        for _ in 0..rounds {
            self.cx.executor().advance_clock(Duration::from_millis(25));
            self.cx.run_until_parked();
        }
    }

    fn draw(&mut self) {
        let overlay = self.overlay.clone();
        self.cx.draw(
            point(px(0.), px(0.)),
            size(px(1100.), px(760.)),
            move |_, _| overlay.into_element(),
        );
        self.cx.run_until_parked();
    }

    /// Look up `text` with a stand-in lookup, run the batch to its end and draw the overlay.
    fn add_batch(
        &mut self,
        text: &str,
        resolve: impl FnMut(&str) -> Option<Vec<ItemData>> + Send + 'static,
    ) {
        let text = text.to_owned();
        self.state.update(self.cx, |st, cx| {
            st.add_by_identifier_with_many(
                &text,
                resolve,
                |_: &mut AppState, _: String, _: &mut gpui::Context<AppState>| {},
                cx,
            )
        });
        for _ in 0..100 {
            if self
                .cx
                .read(|cx| self.state.read(cx).add_identifier_progress().is_none())
            {
                break;
            }
            self.settle(1);
        }
        self.settle(5);
        self.draw();
    }

    fn dialog(&self) -> Option<AddItemsDialog> {
        self.cx
            .read(|cx| self.state.read(cx).add_items_dialog().cloned())
    }

    fn toasts(&self) -> Vec<(String, Option<String>, ToastKind)> {
        self.cx.read(|cx| {
            self.state
                .read(cx)
                .toasts
                .iter()
                .map(|t| (t.title.clone(), t.description.clone(), t.kind))
                .collect()
        })
    }

    fn selected(&self) -> Vec<String> {
        self.cx.read(|cx| self.state.read(cx).selected_keys.clone())
    }

    /// Titles of the regular (top-level, not attachment or note) items, sorted.
    fn titles(&self) -> Vec<String> {
        let db = self.fixture.open_db().expect("reopen db");
        let rows = db
            .query_rows(
                "SELECT title FROM items WHERE deleted = 0 AND parent_key IS NULL
                   AND item_type NOT IN ('attachment','note') ORDER BY title",
                &[],
            )
            .expect("query titles");
        rows.iter()
            .map(|r| r.get_str("title").unwrap_or_default().to_owned())
            .collect()
    }

    fn detail(&self, key: &str) -> zn_db::db::items::ItemDetail {
        let db = self.fixture.open_db().expect("reopen db");
        get_item_detail(&db, key)
            .expect("query item")
            .unwrap_or_else(|| panic!("item {key} exists"))
    }

    /// The key of the one regular item with this title.
    fn key_of(&self, title: &str) -> String {
        let db = self.fixture.open_db().expect("reopen db");
        let rows = db
            .query_rows(
                "SELECT key FROM items WHERE deleted = 0 AND title = ? AND parent_key IS NULL
                   AND item_type NOT IN ('attachment','note')",
                &[text(title)],
            )
            .expect("query key");
        assert_eq!(rows.len(), 1, "one item titled {title:?}");
        rows[0].get_str("key").unwrap().to_owned()
    }
}

fn duplicate_prompt(d: &AddItemsDialog) -> (&'static str, String, String) {
    match &d.prompt {
        AddItemsPrompt::Duplicate(p) => (
            p.existing.matched_on,
            p.existing.key.clone(),
            p.title.clone(),
        ),
        other => panic!("expected the already-in-library question, got {other:?}"),
    }
}

#[gpui::test]
fn an_item_already_in_the_library_is_asked_about_and_the_existing_one_can_be_opened(
    cx: &mut TestAppContext,
) {
    let mut r = rig(cx, "add-items-open-existing", false, |db| {
        put(
            db,
            "EXIST001",
            json!({ "itemType": "journalArticle", "title": "Alpha Paper", "DOI": ALPHA_DOI }),
        );
    });
    let text = format!("{ALPHA_DOI}\nISBN 978-0-13-468599-1");
    r.add_batch(&text, |id| match id {
        ALPHA_DOI => Some(vec![journal("Alpha Paper, published version", ALPHA_DOI)]),
        BETA_ISBN => Some(vec![book("Beta Book", BETA_ISBN)]),
        _ => None,
    });

    // The new book was added; the article that is already there was not added a second time.
    assert_eq!(r.titles(), ["Alpha Paper", "Beta Book"]);
    // One summary, and no "No items added" next to the question.
    assert_eq!(
        r.toasts(),
        vec![("Added 1 item".to_owned(), None, ToastKind::Success)]
    );
    let dialog = r.dialog().expect("a question waits");
    assert_eq!(dialog.waiting(), 0);
    assert_eq!(
        duplicate_prompt(&dialog),
        (
            "DOI",
            "EXIST001".to_owned(),
            "Alpha Paper, published version".to_owned()
        )
    );

    r.state.update(r.cx, |st, cx| {
        st.answer_duplicate_prompt(DuplicateChoice::OpenExisting, cx)
    });
    r.draw();
    assert!(r.dialog().is_none(), "the question is answered");
    assert_eq!(
        r.selected(),
        ["EXIST001"],
        "the item that is already there is shown"
    );
    assert_eq!(
        r.titles(),
        ["Alpha Paper", "Beta Book"],
        "nothing was added"
    );
}

#[gpui::test]
fn each_waiting_question_can_be_skipped_or_answered_with_add_anyway(cx: &mut TestAppContext) {
    let mut r = rig(cx, "add-items-skip-add", false, |db| {
        put(
            db,
            "EXIST001",
            json!({ "itemType": "journalArticle", "title": "Alpha Paper", "DOI": ALPHA_DOI }),
        );
        put(
            db,
            "EXIST002",
            json!({ "itemType": "book", "title": "Domain-Driven Design", "ISBN": GAMMA_ISBN }),
        );
    });
    let text = format!("{ALPHA_DOI}\nISBN 978-0-321-12521-7\nISBN 978-0-13-468599-1");
    r.add_batch(&text, |id| match id {
        ALPHA_DOI => Some(vec![journal("Alpha Paper", ALPHA_DOI)]),
        GAMMA_ISBN => Some(vec![book("Domain-Driven Design", GAMMA_ISBN)]),
        BETA_ISBN => Some(vec![book("Beta Book", BETA_ISBN)]),
        _ => None,
    });
    assert_eq!(
        r.titles(),
        ["Alpha Paper", "Beta Book", "Domain-Driven Design"]
    );

    // Two questions, in the order the identifiers were typed.
    let first = r.dialog().expect("a first question");
    assert_eq!(first.waiting(), 1);
    assert_eq!(duplicate_prompt(&first).0, "DOI");
    r.state.update(r.cx, |st, cx| {
        st.answer_duplicate_prompt(DuplicateChoice::Skip, cx)
    });
    r.draw();
    let second = r.dialog().expect("a second question");
    assert_eq!(second.waiting(), 0);
    assert_eq!(duplicate_prompt(&second).0, "ISBN");
    assert_eq!(r.titles().len(), 3, "skipping adds nothing");

    r.state.update(r.cx, |st, cx| {
        st.answer_duplicate_prompt(DuplicateChoice::AddAnyway, cx)
    });
    r.draw();
    assert!(r.dialog().is_none());
    assert_eq!(
        r.titles(),
        [
            "Alpha Paper",
            "Beta Book",
            "Domain-Driven Design",
            "Domain-Driven Design"
        ],
        "add anyway saved the second copy of the book"
    );
}

#[gpui::test]
fn several_found_items_go_to_a_chooser_and_page_attachments_are_saved_with_the_chosen_ones(
    cx: &mut TestAppContext,
) {
    let mut r = rig(cx, "add-items-chooser", true, |db| {
        put(
            db,
            "HAVE0001",
            json!({ "itemType": "journalArticle", "title": "Already Here", "DOI": "10.1000/already-there" }),
        );
    });
    let found = vec![
        item(json!({
            "itemType": "journalArticle", "title": "First Result Paper",
            "attachments": [
                { "title": "Full Text PDF", "url": "https://example.org/files/one.pdf", "mimeType": "application/pdf" },
                { "title": "Page", "url": "https://example.org/one", "mimeType": "text/html", "snapshot": false }
            ]
        })),
        item(json!({
            "itemType": "journalArticle", "title": "Second Result Paper",
            "attachments": [
                { "title": "Full Text PDF", "url": "https://example.org/files/two.pdf", "mimeType": "application/pdf" }
            ]
        })),
        item(json!({ "itemType": "journalArticle", "title": "Third Result Paper" })),
        item(
            json!({ "itemType": "journalArticle", "title": "Already Here, again", "DOI": "10.1000/already-there" }),
        ),
    ];
    r.add_batch("10.1000/page-list", move |_| Some(found.clone()));

    // Nothing is saved before the user chooses; the item the library already has starts unticked.
    assert_eq!(r.titles(), ["Already Here"]);
    let dialog = r.dialog().expect("the chooser is open");
    let AddItemsPrompt::Choose(prompt) = &dialog.prompt else {
        panic!("expected the chooser, got {:?}", dialog.prompt);
    };
    assert_eq!(
        prompt
            .choices
            .iter()
            .map(|c| c.selected)
            .collect::<Vec<_>>(),
        [true, true, true, false]
    );
    assert_eq!(
        prompt.choices[3].existing.as_ref().map(|e| e.matched_on),
        Some("DOI")
    );
    assert_eq!(prompt.choices[0].attachments.len(), 2);

    r.state.update(r.cx, |st, cx| st.toggle_add_choice(1, cx));
    r.draw();
    r.state.update(r.cx, |st, cx| st.confirm_add_choices(cx));
    // The downloads run in the background after the items are saved.
    r.settle(20);
    r.draw();

    assert!(r.dialog().is_none());
    assert_eq!(
        r.titles(),
        ["Already Here", "First Result Paper", "Third Result Paper"],
        "the unticked rows were not added"
    );
    assert_eq!(r.toasts().last().unwrap().0, "Added 2 items");

    let in_list = r.cx.read(|cx| {
        let items = &r.state.read(cx).items;
        items.iter().find(|item| item.title == "First Result Paper").expect("listed").attachment_count
    });
    assert_eq!(in_list, 2, "the list counts the files");
    let first = r.detail(&r.key_of("First Result Paper"));
    let pdf = first
        .children
        .iter()
        .find(|c| c.content_type.as_deref() == Some("application/pdf"))
        .expect("the PDF the page offered is saved with the item");
    assert_eq!(pdf.link_mode.as_deref(), Some("imported_url"));
    assert!(pdf.has_file, "the PDF's file is stored");
    let page = first
        .children
        .iter()
        .find(|c| c.title == "Page")
        .expect("a page without a snapshot keeps its address as a link");
    assert_eq!(page.link_mode.as_deref(), Some("linked_url"));
    assert!(r
        .detail(&r.key_of("Third Result Paper"))
        .children
        .is_empty());
}

#[gpui::test]
fn a_download_that_fails_keeps_the_address_as_a_link(cx: &mut TestAppContext) {
    let mut r = rig(cx, "add-items-download-fails", true, |_| {});
    let found = vec![
        item(json!({
            "itemType": "journalArticle", "title": "Only Result Paper",
            "attachments": [
                { "title": "Full Text PDF", "url": "https://example.org/files/missing.pdf", "mimeType": "application/pdf" }
            ]
        })),
        item(json!({ "itemType": "journalArticle", "title": "Other Result Paper" })),
    ];
    r.add_batch("10.1000/page-list", move |_| Some(found.clone()));
    r.state.update(r.cx, |st, cx| st.confirm_add_choices(cx));
    r.settle(20);

    let item = r.detail(&r.key_of("Only Result Paper"));
    assert_eq!(item.children.len(), 1);
    assert_eq!(item.children[0].link_mode.as_deref(), Some("linked_url"));
    assert_eq!(item.children[0].title, "Full Text PDF");
}

#[gpui::test]
fn the_chooser_can_add_nothing_or_be_cancelled(cx: &mut TestAppContext) {
    let mut r = rig(cx, "add-items-chooser-none", false, |_| {});
    let found = vec![
        item(json!({ "itemType": "journalArticle", "title": "First Result Paper" })),
        item(json!({ "itemType": "journalArticle", "title": "Second Result Paper" })),
    ];
    let again = found.clone();
    r.add_batch("10.1000/page-list", move |_| Some(found.clone()));
    r.state
        .update(r.cx, |st, cx| st.select_all_add_choices(false, cx));
    r.state.update(r.cx, |st, cx| st.confirm_add_choices(cx));
    assert!(r.dialog().is_none());
    assert!(r.titles().is_empty(), "nothing ticked, nothing added");
    assert_eq!(r.toasts().last().unwrap().0, "No items added");

    r.add_batch("10.1000/page-list-2", move |_| Some(again.clone()));
    assert!(r.dialog().is_some());
    r.state.update(r.cx, |st, cx| st.skip_add_prompt(cx));
    assert!(r.dialog().is_none(), "cancel closes the chooser");
    assert!(r.titles().is_empty());
}

#[gpui::test]
fn duplicate_item_copies_fields_creators_tags_and_collections_but_not_children(
    cx: &mut TestAppContext,
) {
    let mut r = rig(cx, "add-items-duplicate", false, |db| {
        collection(db, "COLDUP01", "Duplicates");
        put(
            db,
            "ORIG0001",
            json!({
                "itemType": "journalArticle", "title": "Original Study", "DOI": ALPHA_DOI, "date": "2020",
                "creators": [{ "creatorType": "author", "firstName": "Ada", "lastName": "Lovelace" }],
                "tags": [{ "tag": "keep" }]
            }),
        );
        add_items_to_collection(db, "COLDUP01", &["ORIG0001".to_owned()]).expect("file the item");
        put(
            db,
            "CHILD001",
            json!({ "itemType": "attachment", "linkMode": "linked_url", "title": "Link",
                    "url": "https://example.org/x", "parentItem": "ORIG0001" }),
        );
        put(
            db,
            "PLAIN001",
            json!({ "itemType": "book", "title": "Plain Book" }),
        );
    });

    // The item list's menu offers it, and "Create Parent Item…" only for a standalone attachment or note.
    let (menu_item, other_menu) = r.cx.read(|cx| {
        let st = r.state.read(cx);
        let regular = st
            .items
            .iter()
            .find(|i| i.key == "ORIG0001")
            .expect("listed")
            .clone();
        let other = st
            .items
            .iter()
            .find(|i| i.key == "PLAIN001")
            .expect("listed")
            .clone();
        (
            item_context_menu(st, &regular),
            item_context_menu(st, &other),
        )
    });
    let action = |menu: &[PopupMenuItem], wanted: &str| {
        menu.iter().find_map(|it| match it {
            PopupMenuItem::Action { label, action, .. } if label == wanted => Some(action.clone()),
            _ => None,
        })
    };
    assert!(matches!(
        action(&menu_item, "Duplicate Item"),
        Some(MenuAction::DuplicateItems(keys)) if keys == ["ORIG0001"]
    ));
    assert!(action(&other_menu, "Create Parent Item…").is_none());

    let run = action(&menu_item, "Duplicate Item").unwrap();
    r.state.update(r.cx, |st, cx| st.run_menu_action(run, cx));
    r.settle(2);

    assert_eq!(
        r.titles(),
        ["Original Study", "Original Study", "Plain Book"]
    );
    let selected = r.selected();
    assert_eq!(selected.len(), 1);
    assert_ne!(selected[0], "ORIG0001", "the copy is selected");
    let copy = r.detail(&selected[0]);
    let original = r.detail("ORIG0001");
    assert_eq!(copy.data["title"], "Original Study");
    assert_eq!(copy.data["DOI"], ALPHA_DOI);
    assert_eq!(copy.data["creators"], original.data["creators"]);
    assert_eq!(copy.collections, ["COLDUP01"]);
    assert!(copy.tags.iter().any(|t| t.tag == "keep"));
    assert!(
        copy.children.is_empty(),
        "attachments and notes are not copied"
    );
    assert_eq!(original.children.len(), 1, "the original keeps its link");

    // A child item is not a top-level item: nothing is copied and the person is told.
    r.state.update(r.cx, |st, cx| {
        st.duplicate_items(vec!["CHILD001".to_owned()], cx)
    });
    assert_eq!(r.titles().len(), 3);
    let last = r.toasts().last().unwrap().clone();
    assert_eq!(
        (last.0.as_str(), last.2),
        ("Could not duplicate the item", ToastKind::Error)
    );
}

#[gpui::test]
fn create_parent_item_from_an_identifier_an_item_type_or_a_matching_library_item(
    cx: &mut TestAppContext,
) {
    let mut r = rig(cx, "add-items-create-parent", true, |db| {
        collection(db, "COLPAR01", "Papers");
        put(
            db,
            "ATT00001",
            json!({ "itemType": "attachment", "linkMode": "linked_url", "title": "Saved page",
                    "url": "https://example.org/saved" }),
        );
        put(
            db,
            "NOTE0001",
            json!({ "itemType": "note", "note": "<p>A thought</p>" }),
        );
        put(
            db,
            "NOTE0002",
            json!({ "itemType": "note", "note": "<p>Another thought</p>" }),
        );
        put(
            db,
            "REG00001",
            json!({ "itemType": "book", "title": "A Regular Book" }),
        );
        add_items_to_collection(db, "COLPAR01", &["ATT00001".to_owned()]).expect("file it");
    });

    // The dialog opens for a standalone attachment or note only.
    r.state.update(r.cx, |st, cx| {
        st.open_create_parent_dialog("ATT00001".to_owned(), cx)
    });
    r.draw();
    let dialog = r.dialog().expect("the dialog is open");
    assert!(matches!(&dialog.prompt, AddItemsPrompt::CreateParent(p) if p.item_key == "ATT00001"));
    r.state.update(r.cx, |st, cx| {
        st.open_create_parent_dialog("REG00001".to_owned(), cx)
    });
    assert!(
        r.dialog().is_some_and(
            |d| matches!(&d.prompt, AddItemsPrompt::CreateParent(p) if p.item_key == "ATT00001")
        ),
        "a regular item cannot get a parent, the open dialog stays"
    );
    assert_eq!(
        r.toasts().last().unwrap().0,
        "Only a standalone attachment or note can get a parent item"
    );

    // Text that is no identifier is refused and nothing changes.
    r.state.update(r.cx, |st, cx| {
        st.create_parent_from_identifier("ATT00001".to_owned(), "just some words", cx)
    });
    assert_eq!(r.toasts().last().unwrap().0, "Not a recognised identifier");
    assert!(
        r.dialog().is_some(),
        "the dialog stays open to fix the text"
    );

    // An identifier: the parent is looked up, takes the attachment's collection, and the attachment moves under it.
    r.state.update(r.cx, |st, cx| {
        st.create_parent_from_identifier("ATT00001".to_owned(), ALPHAFOLD_DOI, cx)
    });
    r.settle(20);
    r.draw();
    assert!(r.dialog().is_none());
    let attachment = r.detail("ATT00001");
    let parent_key = attachment.data["parentItem"]
        .as_str()
        .expect("moved under a parent")
        .to_owned();
    assert!(
        attachment.collections.is_empty(),
        "the child leaves its collections"
    );
    let parent = r.detail(&parent_key);
    assert_eq!(parent.data["itemType"], "journalArticle");
    assert_eq!(parent.data["title"], ALPHAFOLD_TITLE);
    assert_eq!(parent.collections, ["COLPAR01"]);
    assert_eq!(
        r.selected(),
        [parent_key.clone()],
        "the new parent is shown"
    );

    // The same work for a second note: the item that is already there becomes the parent.
    r.state.update(r.cx, |st, cx| {
        st.create_parent_from_identifier("NOTE0001".to_owned(), &format!("doi:{ALPHAFOLD_DOI}"), cx)
    });
    r.settle(20);
    assert_eq!(r.detail("NOTE0001").data["parentItem"], parent_key.as_str());
    assert_eq!(
        r.titles()
            .iter()
            .filter(|t| t.as_str() == ALPHAFOLD_TITLE)
            .count(),
        1,
        "no second copy of the work was created"
    );

    // An empty parent of a chosen type.
    r.state.update(r.cx, |st, cx| {
        st.create_parent_of_type("NOTE0002".to_owned(), "book", cx)
    });
    let note = r.detail("NOTE0002");
    let book_key = note.data["parentItem"]
        .as_str()
        .expect("moved under a parent")
        .to_owned();
    assert_eq!(r.detail(&book_key).data["itemType"], "book");
    r.state.update(r.cx, |st, cx| {
        st.create_parent_of_type("REG00001".to_owned(), "attachment", cx)
    });
    assert_eq!(
        r.toasts().last().unwrap().0,
        "Choose a regular item type for the parent",
        "an attachment cannot be a parent"
    );
}

#[gpui::test]
fn retrieve_metadata_puts_the_pdf_under_the_library_item_the_work_already_has(
    cx: &mut TestAppContext,
) {
    let mut r = rig(cx, "add-items-retrieve-existing", true, |db| {
        collection(db, "COLRET01", "Reading");
        put(
            db,
            "HAVE0001",
            json!({ "itemType": "journalArticle", "title": ALPHAFOLD_TITLE, "DOI": ALPHAFOLD_DOI }),
        );
        put_pdf(
            db,
            "PDF00001",
            "Article\ndoi: 10.1038/\ns41586-021-03819-2.",
        );
        add_items_to_collection(db, "COLRET01", &["PDF00001".to_owned()]).expect("file the PDF");
    });
    r.state.update(r.cx, |st, cx| {
        st.retrieve_metadata_for_pdfs(vec!["PDF00001".to_owned()], cx)
    });
    for _ in 0..40 {
        r.settle(1);
        if !r
            .cx
            .read(|cx| r.state.read(cx).pdf_metadata_progress.active)
        {
            break;
        }
    }
    r.settle(3);

    assert_eq!(r.titles(), [ALPHAFOLD_TITLE], "no second item was created");
    let pdf = r.detail("PDF00001");
    assert_eq!(pdf.data["parentItem"], "HAVE0001");
    assert!(pdf.collections.is_empty());
    assert_eq!(
        r.detail("HAVE0001").collections,
        ["COLRET01"],
        "the item joins the collection the PDF was in"
    );
    assert_eq!(r.toasts().last().unwrap().0, "Found metadata for PDF");
}
