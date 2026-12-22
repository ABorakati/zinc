//! Headless tests for "Add Item by Identifier": the parser, a batch with an injected lookup (two
//! found, one not found), and Ctrl+V / Cmd+V of ordinary text in the focused item list.
//! Every test runs against a throwaway SQLite library, never `data/library.sqlite`.

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use gpui::{
    AppContext as _, ClipboardItem, Entity, Focusable, IntoElement, TestAppContext,
    VisualTestContext, point, px, size,
};
use serde_json::{Map, Value, json};
use zn_base::traits::SqlBackend;
use zn_db::db::collections::{CreateCollectionOptions, create_collection};
use zn_db::db::items::get_item_detail;
use zn_ui_list::ItemsPaneView;
use zn_ui_state::{AppState, LibraryView, ToastKind};
use zn_test_fixtures::{EnvIsolationGuard, TempLibraryFixture};

const COL_KEY: &str = "COLIDENT";
const ALPHA_DOI: &str = "10.1000/alpha-paper";
const BETA_ISBN: &str = "9780134685991";
const MISSING_DOI: &str = "10.1000/xyz";
const PROSE: &str = "Remember to buy milk, eggs and bread";
/// The main shortcut key as the test platform spells it.
const MAIN: &str = if cfg!(target_os = "macos") {
    "cmd"
} else {
    "ctrl"
};

#[test]
fn parser_normalizes_each_identifier_kind_and_ignores_prose() {
    let cases: &[(&str, &[&str])] = &[
        ("10.1038/nature12373", &["10.1038/nature12373"]),
        (
            "https://doi.org/10.1038/NATURE12373",
            &["10.1038/nature12373"],
        ),
        ("doi: 10.1038/Nature12373", &["10.1038/nature12373"]),
        ("PMID: 31452104", &["31452104"]),
        ("PMCID: PMC1234567", &["PMC1234567"]),
        ("arXiv:1706.03762v5", &["1706.03762"]),
        ("https://arxiv.org/abs/2101.01234v2", &["2101.01234"]),
        ("hep-th/9901001", &["hep-th/9901001"]),
        ("arXiv:math.GT/0309135v2", &["math.GT/0309135"]),
        ("0-306-40615-2", &["9780306406157"]),
        ("ISBN-10: 0-306-40615-2", &["9780306406157"]),
        ("978-0-13-468599-1", &[BETA_ISBN]),
        ("ISBN 978-0-13-468599-1", &[BETA_ISBN]),
        // A recognized public web address, not junk.
        (
            "https://example.org/some/page",
            &["https://example.org/some/page"],
        ),
        // One identifier typed two ways is listed once.
        (
            "10.1038/nature12373 https://doi.org/10.1038/NATURE12373",
            &["10.1038/nature12373"],
        ),
        // A batch split on commas and new lines keeps its order.
        (
            "10.1038/nature12373, PMID: 31452104\r\n978-0-13-468599-1\n\narXiv:1706.03762",
            &["10.1038/nature12373", "31452104", BETA_ISBN, "1706.03762"],
        ),
        // Junk: nothing, words, and ISBNs with a wrong check digit.
        ("", &[]),
        ("   \n\t ", &[]),
        ("hello world", &[]),
        (PROSE, &[]),
        ("0-306-40615-3", &[]),
        ("978-0-13-468599-2", &[]),
    ];
    for (text, expected) in cases {
        assert_eq!(
            AppState::parse_add_identifiers(text),
            *expected,
            "input {text:?}"
        );
    }
}

struct Rig<'a> {
    cx: &'a mut VisualTestContext,
    list: Entity<ItemsPaneView>,
    state: Entity<AppState>,
    fixture: TempLibraryFixture,
    _env: EnvIsolationGuard,
}

/// An empty library with one collection selected and the real item list in a test window.
fn rig<'a>(cx: &'a mut TestAppContext, label: &str) -> Rig<'a> {
    let fixture = TempLibraryFixture::empty(label).expect("empty fixture");
    {
        let db = fixture.open_db().expect("open db");
        let options = CreateCollectionOptions {
            key: Some(COL_KEY.to_owned()),
            ..Default::default()
        };
        create_collection(&db, "Identifiers", None, None, options).expect("create collection");
    }
    let env = EnvIsolationGuard::enter(Some(&fixture));
    let app_state =
        AppState::open(Some(fixture.db_path_str().unwrap().to_owned()), false).expect("open");
    cx.update(|cx| cx.set_global(app_state.build_theme_tokens()));
    let state = cx.update(|cx| cx.new(|_| app_state));
    let st = state.clone();
    let (list, vcx) = cx.add_window_view(move |_, cx| ItemsPaneView::new(st, cx));
    let mut r = Rig {
        cx: vcx,
        list,
        state,
        fixture,
        _env: env,
    };
    r.state.update(r.cx, |st, cx| {
        st.set_view(LibraryView::Collection(COL_KEY.to_owned()), cx)
    });
    r.settle(1);
    r
}

impl Rig<'_> {
    /// Advance the test clock and run every ready task, `rounds` times, then redraw the list.
    fn settle(&mut self, rounds: usize) {
        for _ in 0..rounds {
            self.cx.executor().advance_clock(Duration::from_millis(25));
            self.cx.run_until_parked();
        }
        let list = self.list.clone();
        self.cx.draw(
            point(px(0.), px(0.)),
            size(px(1000.), px(800.)),
            move |_, _| list.into_element(),
        );
    }

    fn progress(&self) -> Option<(usize, usize)> {
        self.cx
            .read(|cx| self.state.read(cx).add_identifier_progress())
    }

    fn toasts(&self) -> Vec<(String, Option<String>, ToastKind)> {
        self.cx.read(|cx| {
            let toasts = &self.state.read(cx).toasts;
            toasts
                .iter()
                .map(|t| (t.title.clone(), t.description.clone(), t.kind))
                .collect()
        })
    }

    /// Non-deleted items: `(key, item_type, title, library_id)`, ordered by title.
    fn items(&self) -> Vec<(String, String, String, i64)> {
        let db = self.fixture.open_db().expect("reopen db");
        let sql = "SELECT key, item_type, title, library_id FROM items WHERE deleted = 0 \
                   ORDER BY title";
        let rows = db.query_rows(sql, &[]).expect("query items");
        rows.iter()
            .map(|row| {
                let text = |name| row.get_str(name).unwrap_or_default().to_owned();
                (
                    text("key"),
                    text("item_type"),
                    text("title"),
                    row.get_i64("library_id").unwrap(),
                )
            })
            .collect()
    }
}

fn item(value: Value) -> Map<String, Value> {
    value.as_object().expect("JSON object").clone()
}

#[gpui::test]
fn batch_adds_two_found_items_to_the_selected_collection_and_reports_the_missing_one(
    cx: &mut TestAppContext,
) {
    let mut r = rig(cx, "add-identifier-batch");
    assert!(
        r.cx.read(|cx| r.state.read(cx).auto_attach_pdfs),
        "PDF attaching is on by default"
    );
    assert_eq!(
        (r.progress(), r.items().len(), r.toasts().len()),
        (None, 0, 0)
    );

    let text = format!("{ALPHA_DOI}\nISBN 978-0-13-468599-1, {MISSING_DOI}");
    let calls = Arc::new(Mutex::new(Vec::<String>::new()));
    let calls_in = calls.clone();
    let resolve = move |id: &str| {
        calls_in.lock().unwrap().push(id.to_owned());
        match id {
            ALPHA_DOI => Some(item(json!({
                "itemType": "journalArticle", "title": "Alpha Paper", "DOI": ALPHA_DOI,
            }))),
            BETA_ISBN => Some(item(
                json!({ "itemType": "book", "title": "Beta Book", "ISBN": BETA_ISBN }),
            )),
            _ => None,
        }
    };
    let attached: Rc<RefCell<Vec<String>>> = Rc::default();
    let attached_in = attached.clone();
    r.state.update(r.cx, |st, cx| {
        let attach = move |_: &mut AppState, key: String, _: &mut gpui::Context<AppState>| {
            attached_in.borrow_mut().push(key);
        };
        st.add_by_identifier_with(&text, resolve, attach, cx);
    });
    assert_eq!(r.progress(), Some((0, 3)), "three identifiers are queued");

    for _ in 0..100 {
        if r.progress().is_none() {
            break;
        }
        r.settle(1);
    }
    r.settle(5);
    assert_eq!(r.progress(), None, "the batch finished");

    // Each identifier was looked up once, in its normalized form.
    assert_eq!(
        *calls.lock().unwrap(),
        [ALPHA_DOI, BETA_ISBN, MISSING_DOI].map(String::from),
    );

    // Exactly one summary toast.
    assert_eq!(
        r.toasts(),
        vec![(
            "Added 2 items".to_owned(),
            Some(format!("Not found: {MISSING_DOI}")),
            ToastKind::Success
        )]
    );

    // Two real items, no placeholder for the missing DOI, in the open library and collection.
    let items = r.items();
    let shown: Vec<_> = items
        .iter()
        .map(|(_, ty, title, _)| (ty.as_str(), title.as_str()))
        .collect();
    assert_eq!(
        shown,
        [("journalArticle", "Alpha Paper"), ("book", "Beta Book")]
    );
    let library = r.cx.read(|cx| r.state.read(cx).library_id);
    let db = r.fixture.open_db().expect("reopen db");
    for (key, _, title, library_id) in &items {
        assert_eq!(*library_id, library, "{title} is in the open library");
        let detail = get_item_detail(&db, key).unwrap().expect("item exists");
        assert_eq!(
            detail.collections,
            [COL_KEY],
            "{title} is in the selected collection"
        );
    }
    assert_eq!(
        get_item_detail(&db, &items[0].0).unwrap().unwrap().data["DOI"],
        ALPHA_DOI
    );
    assert_eq!(
        get_item_detail(&db, &items[1].0).unwrap().unwrap().data["ISBN"],
        BETA_ISBN
    );

    // The PDF callback received the real keys of the two new items.
    let mut attached_keys = attached.borrow().clone();
    attached_keys.sort();
    let mut item_keys: Vec<_> = items.iter().map(|i| i.0.clone()).collect();
    item_keys.sort();
    assert_eq!(attached_keys, item_keys);
}

#[gpui::test]
fn pasting_prose_into_the_focused_list_is_not_taken_and_adds_nothing(cx: &mut TestAppContext) {
    let mut r = rig(cx, "add-identifier-paste");

    let list = r.list.clone();
    r.cx.update(|window, cx| {
        let handle = list.read(cx).focus_handle(cx);
        window.focus(&handle, cx);
    });
    r.settle(1);
    assert!(r.cx.update(|window, cx| list.read(cx).focus_handle(cx).is_focused(window)));

    r.cx.update(|_, cx| cx.write_to_clipboard(ClipboardItem::new_string(PROSE.to_owned())));
    r.cx.simulate_keystrokes(&format!("{MAIN}-v"));
    r.settle(20);

    assert_eq!(
        (r.progress(), r.items().len(), r.toasts().len()),
        (None, 0, 0)
    );
    assert!(
        !r.state
            .update(r.cx, |st, cx| st.paste_identifiers(PROSE, cx))
    );
}
