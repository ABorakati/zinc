//! Item menu entries the old app had (Open, Locate, collections, read marks, My Publications,
//! Export…), the Locate engines behind them, the read / unread file, tag changes on big
//! libraries, and the window-level keys (tabs, quick search, adding items).

use std::sync::{Arc, Mutex};
use std::time::Duration;

use gpui::{
    point, px, size, AppContext as _, Entity, Focusable, IntoElement, TestAppContext,
    VisualTestContext,
};
use serde_json::{json, Value};
use zn_base::traits::{SqlBackend as _, SqlValue};
use zn_db::db::collections::{create_collection, CreateCollectionOptions};
use zn_db::db::items::get_item_detail;
use zn_gpui_app::ZincApp;
use zn_ui_state::backend::load_read_keys_from;
use zn_ui_state::{
    ActiveDialog, ActiveTab, AppState, ExtraState, LibraryView, PopupMenuItem, ReaderTabInfo,
};
use zn_ui_tests::{
    run_headless_gpui_with_fixture, EnvIsolationGuard, TempLibraryFixture, ZnTestHarness,
};

const ALPHA: &str = "MENUA001";
const BETA: &str = "MENUB002";
const BARE: &str = "MENUC003";

const OLD: &str = "2024-01-01T00:00:00Z";
const FUTURE: &str = "2999-01-01T00:00:00Z";

// ---------------------------------------------------------------- seeding

#[allow(clippy::too_many_arguments)]
fn seed_item(
    fixture: &TempLibraryFixture,
    key: &str,
    item_type: &str,
    title: &str,
    extra: Value,
    date_added: &str,
    deleted: i64,
    parent: Option<&str>,
) {
    let db = fixture.open_db().expect("open fixture");
    insert_item(
        &db, key, item_type, title, extra, date_added, deleted, parent,
    );
}

#[allow(clippy::too_many_arguments)]
fn insert_item(
    db: &dyn zn_base::traits::SqlBackend,
    key: &str,
    item_type: &str,
    title: &str,
    extra: Value,
    date_added: &str,
    deleted: i64,
    parent: Option<&str>,
) {
    let mut data = json!({"key": key, "itemType": item_type, "title": title});
    if let (Some(base), Some(more)) = (data.as_object_mut(), extra.as_object()) {
        for (k, v) in more {
            base.insert(k.clone(), v.clone());
        }
    }
    db.execute(
        "INSERT INTO items(key, item_type, parent_key, title, creators_summary, year, data, date_added, date_modified, library_id, deleted)
         VALUES(?, ?, ?, ?, '', NULL, ?, ?, ?, 1, ?)",
        &[
            SqlValue::Text(key.to_owned()),
            SqlValue::Text(item_type.to_owned()),
            parent.map_or(SqlValue::Null, |p| SqlValue::Text(p.to_owned())),
            SqlValue::Text(title.to_owned()),
            SqlValue::Text(data.to_string()),
            SqlValue::Text(date_added.to_owned()),
            SqlValue::Text(date_added.to_owned()),
            SqlValue::Integer(deleted),
        ],
    )
    .expect("insert item");
}

fn seed_three(fixture: &TempLibraryFixture) {
    seed_item(
        fixture,
        ALPHA,
        "journalArticle",
        "Alpha study",
        json!({"url": "https://example.org/alpha", "DOI": "10.1000/alpha", "date": "2023-05-01"}),
        OLD,
        0,
        None,
    );
    seed_item(
        fixture,
        BETA,
        "book",
        "Beta book",
        json!({"DOI": "10.1000/beta"}),
        OLD,
        0,
        None,
    );
    seed_item(
        fixture,
        BARE,
        "journalArticle",
        "Bare item",
        json!({}),
        OLD,
        0,
        None,
    );
}

// ---------------------------------------------------------------- menu helpers

fn labels(items: &[PopupMenuItem]) -> Vec<String> {
    items
        .iter()
        .filter_map(|i| match i {
            PopupMenuItem::Action { label, .. } => Some(label.clone()),
            _ => None,
        })
        .collect()
}

fn open_menu_for(h: &ZnTestHarness, cx: &mut gpui::App, key: &str) {
    h.state.update(cx, |st, cx| {
        let item = st
            .items
            .iter()
            .find(|i| i.key == key)
            .cloned()
            .expect("the item is in the list");
        let entries = zn_ui_list::item_context_menu(st, &item);
        st.open_popup_menu(point(px(10.), px(10.)), 260., entries, cx);
    });
}

fn menu_labels(h: &ZnTestHarness, cx: &mut gpui::App) -> Vec<String> {
    h.state
        .read(cx)
        .open_menu
        .as_ref()
        .map(|m| labels(&m.items))
        .unwrap_or_default()
}

/// Choose the entry of the open menu with this label, as a click does.
fn click(h: &ZnTestHarness, cx: &mut gpui::App, label: &str) {
    let (action, disabled) = {
        let st = h.state.read(cx);
        let menu = st.open_menu.as_ref().expect("a menu is open");
        menu.items
            .iter()
            .find_map(|i| match i {
                PopupMenuItem::Action {
                    label: l,
                    action,
                    disabled,
                    ..
                } if l == label => Some((action.clone(), *disabled)),
                _ => None,
            })
            .unwrap_or_else(|| {
                panic!(
                    "the menu has no entry \"{label}\": {:?}",
                    labels(&menu.items)
                )
            })
    };
    assert!(!disabled, "\"{label}\" is greyed out");
    h.state.update(cx, |st, cx| st.run_menu_action(action, cx));
}

fn capture_urls(h: &ZnTestHarness, cx: &mut gpui::App) -> Arc<Mutex<Vec<String>>> {
    let seen: Arc<Mutex<Vec<String>>> = Arc::default();
    let sink = Arc::clone(&seen);
    h.state.update(cx, |st, _| {
        st.extra.url_open_hook = Some(Arc::new(move |url: &str| {
            sink.lock().unwrap().push(url.to_owned());
            Ok(())
        }));
    });
    seen
}

fn toast_titles(h: &ZnTestHarness, cx: &mut gpui::App) -> Vec<String> {
    h.state
        .read(cx)
        .toasts
        .iter()
        .map(|t| t.title.clone())
        .collect()
}

// ---------------------------------------------------------------- the menu

#[test]
fn item_menu_has_the_entries_the_old_app_had() {
    let fixture = TempLibraryFixture::empty("menus-extra-entries").expect("fixture");
    seed_three(&fixture);
    run_headless_gpui_with_fixture(fixture, |fixture, cx| {
        let h = ZnTestHarness::from_fixture(fixture, cx).expect("open fixture");
        open_menu_for(&h, cx, ALPHA);
        let got = menu_labels(&h, cx);
        for want in [
            "Open",
            "Locate ›",
            "References…",
            "Mark as Read",
            "Mark as Unread",
            "Show in collection… ›",
            "Add to collection ›",
            "Show in My Publications",
            "Create Bibliography from Items…",
            "Export Item…",
        ] {
            assert!(
                got.iter().any(|l| l == want),
                "missing \"{want}\" in {got:?}"
            );
        }
    });
}

#[test]
fn open_goes_to_the_link_then_the_doi_and_says_when_there_is_nothing() {
    let fixture = TempLibraryFixture::empty("menus-extra-open").expect("fixture");
    seed_three(&fixture);
    run_headless_gpui_with_fixture(fixture, |fixture, cx| {
        let h = ZnTestHarness::from_fixture(fixture, cx).expect("open fixture");
        let seen = capture_urls(&h, cx);

        open_menu_for(&h, cx, ALPHA);
        click(&h, cx, "Open");
        open_menu_for(&h, cx, BETA);
        click(&h, cx, "Open");
        assert_eq!(
            *seen.lock().unwrap(),
            ["https://example.org/alpha", "https://doi.org/10.1000/beta"],
            "the link first, then the DOI"
        );

        open_menu_for(&h, cx, BARE);
        click(&h, cx, "Open");
        assert!(
            toast_titles(&h, cx)
                .iter()
                .any(|t| t == "No attachment or link to open"),
            "an item with nothing to open says so"
        );
    });
}

#[test]
fn locate_submenu_follows_the_engine_list_and_the_list_is_kept() {
    const OPEN_SEARCH: &str = r#"<?xml version="1.0"?>
<OpenSearchDescription xmlns="http://a9.com/-/spec/opensearch/1.1/" xmlns:z="http://www.zotero.org/namespaces/openSearch#">
  <ShortName>Example</ShortName>
  <LongName>Example Library Search</LongName>
  <Url type="text/html" template="https://example.org/s?q={z:title}">
    <Param name="mode" value="advanced"/>
  </Url>
</OpenSearchDescription>"#;

    let fixture = TempLibraryFixture::empty("menus-extra-locate").expect("fixture");
    seed_three(&fixture);
    run_headless_gpui_with_fixture(fixture, |fixture, cx| {
        let h = ZnTestHarness::from_fixture(fixture, cx).expect("open fixture");
        let seen = capture_urls(&h, cx);

        open_menu_for(&h, cx, ALPHA);
        click(&h, cx, "Locate ›");
        assert_eq!(
            menu_labels(&h, cx),
            [
                "‹ Back",
                "View Online",
                "Library Lookup",
                "Show File",
                "Google Scholar"
            ],
            "Zotero's default engine stands in for the built-in Google Scholar row"
        );
        // No resolver is set, no file is attached: those rows are greyed out.
        let disabled: Vec<String> = h
            .state
            .read(cx)
            .open_menu
            .as_ref()
            .unwrap()
            .items
            .iter()
            .filter_map(|i| match i {
                PopupMenuItem::Action {
                    label,
                    disabled: true,
                    ..
                } => Some(label.clone()),
                _ => None,
            })
            .collect();
        assert_eq!(disabled, ["Library Lookup", "Show File"]);

        click(&h, cx, "View Online");
        open_menu_for(&h, cx, ALPHA);
        click(&h, cx, "Locate ›");
        click(&h, cx, "Google Scholar");
        {
            let urls = seen.lock().unwrap();
            assert_eq!(urls[0], "https://example.org/alpha");
            assert!(
                urls[1]
                    .starts_with("https://scholar.google.com/scholar?as_q=&as_epq=Alpha%20study&"),
                "the engine's template is filled in from the item: {}",
                urls[1]
            );
        }

        // Add an engine from an OpenSearch address; it joins the menu after a divider.
        h.state.update(cx, |st, cx| {
            st.extra.locate_fetch_hook = Some(Arc::new(|_url: &str| Ok(OPEN_SEARCH.to_owned())));
            st.locate_add_from_url("https://example.org/opensearch.xml", cx);
        });
        let names: Vec<String> = h
            .state
            .read(cx)
            .extra
            .locate_engines
            .iter()
            .map(|e| e.name.clone())
            .collect();
        assert_eq!(names, ["Google Scholar", "Example Library Search"]);
        open_menu_for(&h, cx, ALPHA);
        click(&h, cx, "Locate ›");
        assert!(menu_labels(&h, cx).contains(&"Example Library Search".to_owned()));
        click(&h, cx, "Example Library Search");
        assert_eq!(
            seen.lock().unwrap().last().map(String::as_str),
            Some("https://example.org/s?q=Alpha%20study&mode=advanced")
        );

        // Turn it off, move it, remove it: the menu and the saved list follow.
        h.state
            .update(cx, |st, cx| st.locate_set_enabled(1, false, cx));
        open_menu_for(&h, cx, ALPHA);
        click(&h, cx, "Locate ›");
        assert!(!menu_labels(&h, cx).contains(&"Example Library Search".to_owned()));
        h.state.update(cx, |st, cx| st.locate_move(1, -1, cx));
        assert_eq!(
            ExtraState::open(false).locate_engines[0].name,
            "Example Library Search",
            "the order is saved"
        );
        assert!(
            !ExtraState::open(false).locate_engines[0].enabled,
            "so is the switch"
        );

        // "Back" returns to the item menu.
        click(&h, cx, "‹ Back");
        assert!(menu_labels(&h, cx).contains(&"Locate ›".to_owned()));

        h.state.update(cx, |st, cx| st.locate_remove(0, cx));
        assert_eq!(ExtraState::open(false).locate_engines.len(), 1);
        h.state.update(cx, |st, cx| {
            st.locate_move(0, 3, cx);
            st.locate_restore_defaults(cx);
        });
        let saved = ExtraState::open(false).locate_engines;
        assert_eq!(saved.len(), 1);
        assert_eq!(saved[0].name, "Google Scholar");
        assert!(saved[0].enabled);
    });
}

#[test]
fn engines_import_from_zotero_by_name() {
    let fixture = TempLibraryFixture::empty("menus-extra-import").expect("fixture");
    let zotero = fixture.dir.join("zotero-data");
    std::fs::create_dir_all(zotero.join("locate")).expect("locate folder");
    std::fs::write(
        zotero.join("locate").join("engines.json"),
        r#"[
            {"_name":"Google Scholar","_urlTemplate":"https://scholar.example/s?q={searchTerms}","_urlNamespaces":{}},
            {"_name":"WorldCat","_urlTemplate":"https://worldcat.org/search?q={searchTerms}","_hidden":true}
        ]"#,
    )
    .expect("write engines.json");
    run_headless_gpui_with_fixture(fixture, move |fixture, cx| {
        let h = ZnTestHarness::from_fixture(fixture, cx).expect("open fixture");
        let dir = fixture.dir.join("zotero-data");
        h.state
            .update(cx, |st, cx| st.locate_import_from_zotero(Some(dir), cx));
        let engines = h.state.read(cx).extra.locate_engines.clone();
        assert_eq!(engines.len(), 2, "one replaced in place, one added");
        assert_eq!(engines[0].name, "Google Scholar");
        assert_eq!(
            engines[0].url_template,
            "https://scholar.example/s?q={searchTerms}"
        );
        assert_eq!(engines[1].name, "WorldCat");
        assert!(!engines[1].enabled, "Zotero's hidden flag turns it off");
        assert!(toast_titles(&h, cx)
            .iter()
            .any(|t| t == "Imported from Zotero"));

        // A folder with no engines file says so and changes nothing.
        let missing = fixture.dir.join("nowhere");
        h.state
            .update(cx, |st, cx| st.locate_import_from_zotero(Some(missing), cx));
        assert_eq!(h.state.read(cx).extra.locate_engines.len(), 2);
        assert!(toast_titles(&h, cx).iter().any(|t| t == "Could not import"));
    });
}

#[test]
fn collection_entries_add_show_and_tick() {
    let fixture = TempLibraryFixture::empty("menus-extra-collections").expect("fixture");
    seed_three(&fixture);
    let (child_key, solo_key) = {
        let db = fixture.open_db().expect("open fixture");
        let parent = create_collection(
            &db,
            "Parent",
            None,
            Some(1),
            CreateCollectionOptions::default(),
        )
        .expect("parent");
        let child = create_collection(
            &db,
            "Child",
            Some(parent.key.as_str()),
            Some(1),
            CreateCollectionOptions::default(),
        )
        .expect("child");
        let solo = create_collection(
            &db,
            "Solo",
            None,
            Some(1),
            CreateCollectionOptions::default(),
        )
        .expect("solo");
        zn_db::db::collections::add_items_to_collection(&db, &solo.key, &[ALPHA.to_owned()])
            .expect("alpha in solo");
        (child.key, solo.key)
    };
    run_headless_gpui_with_fixture(fixture, move |fixture, cx| {
        let h = ZnTestHarness::from_fixture(fixture, cx).expect("open fixture");

        // The tree: a collection with subcollections opens a list that starts with itself.
        open_menu_for(&h, cx, ALPHA);
        click(&h, cx, "Add to collection ›");
        assert_eq!(menu_labels(&h, cx), ["‹ Back", "Parent ›", "Solo"]);
        let solo_row = h
            .state
            .read(cx)
            .open_menu
            .as_ref()
            .unwrap()
            .items
            .iter()
            .find_map(|i| match i {
                PopupMenuItem::Action {
                    label,
                    checked,
                    disabled,
                    ..
                } if label == "Solo" => Some((*checked, *disabled)),
                _ => None,
            })
            .expect("the Solo row");
        assert_eq!(
            solo_row,
            (true, true),
            "the item is already in Solo: ticked, not pickable"
        );

        click(&h, cx, "Parent ›");
        assert_eq!(menu_labels(&h, cx), ["‹ Back", "Parent", "Child"]);
        click(&h, cx, "Child");
        let db = fixture.open_db().expect("open fixture");
        let detail = get_item_detail(&db, ALPHA).expect("detail").expect("item");
        assert!(
            detail.collections.contains(&child_key),
            "added to the chosen collection"
        );
        assert!(
            detail.collections.contains(&solo_key),
            "and still in the first"
        );

        // Show in collection: one row per collection the item is in; choosing one opens it.
        open_menu_for(&h, cx, ALPHA);
        click(&h, cx, "Show in collection… ›");
        assert_eq!(menu_labels(&h, cx), ["‹ Back", "Child", "Solo"]);
        click(&h, cx, "Child");
        assert_eq!(
            h.state.read(cx).view,
            LibraryView::Collection(child_key.clone())
        );
        assert_eq!(h.state.read(cx).items.len(), 1);

        // An item in no collection has nothing to show.
        h.state
            .update(cx, |st, cx| st.set_view(LibraryView::MyLibrary, cx));
        open_menu_for(&h, cx, BARE);
        let greyed = h
            .state
            .read(cx)
            .open_menu
            .as_ref()
            .unwrap()
            .items
            .iter()
            .any(|i| matches!(i, PopupMenuItem::Action { label, disabled: true, .. } if label == "Show in collection… ›"));
        assert!(greyed);
    });
}

#[test]
fn read_marks_my_publications_export_and_references_entries_act() {
    let fixture = TempLibraryFixture::empty("menus-extra-acts").expect("fixture");
    seed_three(&fixture);
    run_headless_gpui_with_fixture(fixture, |fixture, cx| {
        let h = ZnTestHarness::from_fixture(fixture, cx).expect("open fixture");
        let unread = |cx: &mut gpui::App| {
            let st = h.state.read(cx);
            let item = st.items.iter().find(|i| i.key == ALPHA).unwrap();
            st.is_unread(item)
        };

        // Mark as Unread / Read.
        assert!(!unread(cx), "an item older than the read state starts read");
        open_menu_for(&h, cx, ALPHA);
        click(&h, cx, "Mark as Unread");
        assert!(unread(cx));
        let file: Value =
            serde_json::from_str(&std::fs::read_to_string(&fixture.read_state_path).unwrap())
                .unwrap();
        assert_eq!(file["items"][ALPHA], false, "saved in the old file format");
        open_menu_for(&h, cx, ALPHA);
        click(&h, cx, "Mark as Read");
        assert!(!unread(cx));

        // My Publications.
        open_menu_for(&h, cx, ALPHA);
        click(&h, cx, "Show in My Publications");
        let db = fixture.open_db().expect("open fixture");
        let in_pubs = |db: &dyn zn_base::traits::SqlBackend| {
            get_item_detail(db, ALPHA)
                .unwrap()
                .unwrap()
                .data
                .get("inPublications")
                .and_then(Value::as_bool)
        };
        assert_eq!(in_pubs(&db), Some(true));
        open_menu_for(&h, cx, ALPHA);
        assert!(menu_labels(&h, cx).contains(&"Remove from My Publications".to_owned()));
        click(&h, cx, "Remove from My Publications");
        assert_eq!(in_pubs(&db), None);

        // Export opens the export dialog on the selection.
        open_menu_for(&h, cx, ALPHA);
        click(&h, cx, "Export Item…");
        let st = h.state.read(cx);
        assert!(matches!(
            &st.open_dialog,
            Some(ActiveDialog::ExportLibrary { scope }) if scope == "selected:1"
        ));
        assert_eq!(st.selected_keys, [ALPHA]);

        // References needs the paper's PDF.
        h.state.update(cx, |st, _| st.open_dialog = None);
        open_menu_for(&h, cx, BETA);
        click(&h, cx, "References…");
        assert!(toast_titles(&h, cx)
            .iter()
            .any(|t| t == "No PDF to read references from"));

        // Create Bibliography runs without opening anything else.
        open_menu_for(&h, cx, ALPHA);
        click(&h, cx, "Create Bibliography from Items…");
        assert!(h.state.read(cx).open_menu.is_none());
    });
}

// ---------------------------------------------------------------- read state

#[test]
fn read_state_follows_the_old_rule_and_format() {
    let fixture = TempLibraryFixture::empty("menus-extra-read-state").expect("fixture");
    // The file the old app wrote: it began in 2020, and it knows ALPHA is read.
    std::fs::write(
        &fixture.read_state_path,
        r#"{"_version":1,"_installedAt":"2020-01-01T00:00:00.000Z","_enabled":true,"items":{"MENUA001":true}}"#,
    )
    .expect("old read-state file");
    seed_three(&fixture);
    seed_item(
        &fixture,
        "RSNEW001",
        "book",
        "Added later",
        json!({}),
        FUTURE,
        0,
        None,
    );
    run_headless_gpui_with_fixture(fixture, |fixture, cx| {
        let h = ZnTestHarness::from_fixture(fixture, cx).expect("open fixture");
        let is_unread = |cx: &mut gpui::App, key: &str| {
            let st = h.state.read(cx);
            let item = st.items.iter().find(|i| i.key == key).unwrap();
            st.is_unread(item)
        };
        assert!(!is_unread(cx, ALPHA), "marked read in the old file");
        assert!(is_unread(cx, BETA), "added after 2020 and never opened");
        assert!(is_unread(cx, "RSNEW001"));

        // A fresh library only dots what is added after it began.
        assert_eq!(
            load_read_keys_from(&fixture.read_state_path),
            std::collections::HashSet::from([ALPHA.to_owned()])
        );

        // Space / M: one toggle marks the unread ones read, and it is saved at once.
        let keys = vec![BETA.to_owned(), "RSNEW001".to_owned()];
        h.state.update(cx, |st, cx| st.toggle_read(&keys, cx));
        assert!(!is_unread(cx, BETA) && !is_unread(cx, "RSNEW001"));
        let file: Value =
            serde_json::from_str(&std::fs::read_to_string(&fixture.read_state_path).unwrap())
                .unwrap();
        assert_eq!(
            file["_installedAt"], "2020-01-01T00:00:00.000Z",
            "the install time is kept"
        );
        assert_eq!(file["_version"], 1);
        assert_eq!(file["items"][BETA], true);
        assert_eq!(file["items"]["RSNEW001"], true);
        assert_eq!(file["items"][ALPHA], true);

        // Toggling again marks them unread: the file says false, and a restart keeps it.
        h.state.update(cx, |st, cx| st.toggle_read(&keys, cx));
        assert!(is_unread(cx, BETA));
        let file: Value =
            serde_json::from_str(&std::fs::read_to_string(&fixture.read_state_path).unwrap())
                .unwrap();
        assert_eq!(file["items"][BETA], false);
    });
}

#[test]
fn read_state_survives_a_restart() {
    let fixture = TempLibraryFixture::empty("menus-extra-read-restart").expect("fixture");
    seed_three(&fixture);
    seed_item(
        &fixture,
        "RSNEW001",
        "book",
        "Added later",
        json!({}),
        FUTURE,
        0,
        None,
    );
    run_headless_gpui_with_fixture(fixture, |fixture, cx| {
        let h = ZnTestHarness::from_fixture(fixture, cx).expect("open fixture");
        let unread_of = |st: &AppState, key: &str| {
            let item = st.items.iter().find(|i| i.key == key).unwrap();
            st.is_unread(item)
        };
        assert!(
            unread_of(h.state.read(cx), "RSNEW001"),
            "an item added after the file began is new"
        );
        h.state.update(cx, |st, cx| {
            st.mark_read("RSNEW001", true, cx);
            st.mark_read(ALPHA, false, cx);
        });
        // The file is on disk in the old format with both marks.
        let file: Value =
            serde_json::from_str(&std::fs::read_to_string(&fixture.read_state_path).unwrap())
                .unwrap();
        assert_eq!(file["items"]["RSNEW001"], true);
        assert_eq!(file["items"][ALPHA], false);
        assert!(file["_installedAt"].is_string());
        assert_eq!(file["_version"], 1);

        // Restart: the next run reads the same file.
        let db = fixture.db_path_str().unwrap().to_owned();
        drop(h);
        let second = AppState::open(Some(db), false).expect("reopen");
        assert!(
            !unread_of(&second, "RSNEW001"),
            "still read after a restart"
        );
        assert!(
            unread_of(&second, ALPHA),
            "still marked unread after a restart"
        );
    });
}

// ---------------------------------------------------------------- tags

#[test]
fn tag_rename_and_delete_reach_child_trashed_and_over_five_thousand_items() {
    let fixture = TempLibraryFixture::empty("menus-extra-tags").expect("fixture");
    {
        let db = fixture.open_db().expect("open fixture");
        db.begin_transaction().expect("begin");
        for n in 0..6000 {
            let key = format!("TG{n:06}");
            insert_item(
                &db,
                &key,
                "journalArticle",
                &format!("Paper {n}"),
                json!({}),
                OLD,
                0,
                None,
            );
            db.execute(
                "INSERT INTO item_tags(item_key, tag, type) VALUES(?, 'old-tag', 0)",
                &[SqlValue::Text(key)],
            )
            .expect("tag item");
        }
        // A note under the first item, and an item in the Trash.
        insert_item(
            &db,
            "TGNOTE01",
            "note",
            "A note",
            json!({"note": "<p>x</p>"}),
            OLD,
            0,
            Some("TG000000"),
        );
        insert_item(&db, "TGTRASH1", "book", "Trashed", json!({}), OLD, 1, None);
        for key in ["TGNOTE01", "TGTRASH1"] {
            db.execute(
                "INSERT INTO item_tags(item_key, tag, type) VALUES(?, 'old-tag', 0)",
                &[SqlValue::Text(key.to_owned())],
            )
            .expect("tag extra item");
        }
        db.commit().expect("commit");
    }
    run_headless_gpui_with_fixture(fixture, |fixture, cx| {
        let h = ZnTestHarness::from_fixture(fixture, cx).expect("open fixture");
        let count = |tag: &str| -> i64 {
            let db = fixture.open_db().expect("open fixture");
            db.query_rows(
                "SELECT count(*) AS n FROM item_tags WHERE tag = ?",
                &[SqlValue::Text(tag.to_owned())],
            )
            .expect("count")[0]
                .get_i64("n")
                .unwrap_or(-1)
        };
        assert_eq!(count("old-tag"), 6002);

        h.state
            .update(cx, |st, cx| st.rename_tag("old-tag", "new-tag", cx));
        assert_eq!(count("old-tag"), 0, "no item keeps the old name");
        assert_eq!(
            count("new-tag"),
            6002,
            "child, trashed and the 6,000 items all moved"
        );

        h.state.update(cx, |st, cx| st.delete_tag("new-tag", cx));
        assert_eq!(count("new-tag"), 0, "delete reaches them all too");
    });
}

// ---------------------------------------------------------------- tabs at the state level

#[test]
fn tab_functions_walk_library_documents_and_settings() {
    let fixture = TempLibraryFixture::empty("menus-extra-tabs-state").expect("fixture");
    run_headless_gpui_with_fixture(fixture, |fixture, cx| {
        let h = ZnTestHarness::from_fixture(fixture, cx).expect("open fixture");
        let tab = |id: &str| ReaderTabInfo {
            id: id.to_owned(),
            item_key: "X".to_owned(),
            title: id.to_owned(),
            file_path: None,
            content_type: "application/pdf".to_owned(),
        };
        h.state.update(cx, |st, cx| {
            st.reader_tabs.push(tab("DOC1"));
            st.reader_tabs.push(tab("DOC2"));
            assert_eq!(
                st.tab_order(),
                [
                    ActiveTab::Library,
                    ActiveTab::Reader("DOC1".into()),
                    ActiveTab::Reader("DOC2".into())
                ]
            );
            st.step_tab(1, cx);
            assert_eq!(st.active_tab, ActiveTab::Reader("DOC1".into()));
            st.step_tab(1, cx);
            st.step_tab(1, cx);
            assert_eq!(st.active_tab, ActiveTab::Library, "wraps around");
            st.step_tab(-1, cx);
            assert_eq!(
                st.active_tab,
                ActiveTab::Reader("DOC2".into()),
                "and backwards"
            );

            st.open_settings(None, cx);
            assert_eq!(st.tab_order().last(), Some(&ActiveTab::Settings));
            st.go_to_tab(9, cx);
            assert_eq!(st.active_tab, ActiveTab::Settings, "9 is the last tab");
            st.go_to_tab(2, cx);
            assert_eq!(st.active_tab, ActiveTab::Reader("DOC1".into()));
            st.go_to_tab(1, cx);
            assert_eq!(st.active_tab, ActiveTab::Library);
            assert!(!st.close_active_tab(cx), "the library tab stays");

            st.go_to_tab(2, cx);
            assert!(st.close_active_tab(cx));
            assert_eq!(st.reader_tabs.len(), 1);
            assert_eq!(st.active_tab, ActiveTab::Library);
        });
    });
}

// ---------------------------------------------------------------- keys in a window

const MAIN: &str = if cfg!(target_os = "macos") {
    "cmd"
} else {
    "ctrl"
};

struct Rig<'a> {
    cx: &'a mut VisualTestContext,
    app: Entity<ZincApp>,
    state: Entity<AppState>,
    _fixture: TempLibraryFixture,
    _env: EnvIsolationGuard,
}

fn rig<'a>(cx: &'a mut TestAppContext, label: &str) -> Rig<'a> {
    let fixture = TempLibraryFixture::empty(label).expect("fixture");
    seed_three(&fixture);
    let env = EnvIsolationGuard::enter(Some(&fixture));
    let app_state =
        AppState::open(Some(fixture.db_path_str().unwrap().to_owned()), false).expect("open");
    cx.update(|cx| cx.set_global(app_state.build_theme_tokens()));
    let state = cx.update(|cx| cx.new(|_| app_state));
    let st = state.clone();
    let (app, vcx) = cx.add_window_view(move |_, cx| ZincApp::new(st, cx));
    let mut r = Rig {
        cx: vcx,
        app,
        state,
        _fixture: fixture,
        _env: env,
    };
    r.focus_app();
    r
}

impl Rig<'_> {
    fn settle(&mut self) {
        self.cx.executor().advance_clock(Duration::from_millis(50));
        self.cx.run_until_parked();
        let app = self.app.clone();
        self.cx.draw(
            point(px(0.), px(0.)),
            size(px(1280.), px(800.)),
            move |_, _| app.into_element(),
        );
    }

    fn focus_app(&mut self) {
        let app = self.app.clone();
        self.cx.update(|window, cx| {
            let handle = app.read(cx).focus_handle(cx);
            window.focus(&handle, cx);
        });
        self.settle();
    }

    fn press(&mut self, keys: &str) {
        self.cx.simulate_keystrokes(keys);
        self.settle();
    }

    fn search_focused(&mut self) -> bool {
        let app = self.app.clone();
        self.cx.update(|window, cx| {
            let pane = app.read(cx).test_items_pane().clone();
            pane.read(cx).search_has_focus(window, cx)
        })
    }

    fn active_tab(&self) -> ActiveTab {
        self.cx.read(|cx| self.state.read(cx).active_tab.clone())
    }

    fn dialog(&self) -> Option<ActiveDialog> {
        self.cx.read(|cx| self.state.read(cx).open_dialog.clone())
    }

    fn close_dialog(&mut self) {
        self.state.update(self.cx, |s, cx| {
            s.open_dialog = None;
            cx.notify();
        });
        // The dialog's input held the keyboard; the window takes it back, as after a click.
        self.focus_app();
    }
}

#[gpui::test]
fn ctrl_f_and_the_search_keys_go_to_the_quick_search_box(cx: &mut TestAppContext) {
    let mut r = rig(cx, "menus-extra-search-keys");
    assert!(!r.search_focused(), "the box starts without the keyboard");
    r.press(&format!("{MAIN}-f"));
    assert!(r.search_focused(), "Ctrl+F goes to the quick search box");

    r.focus_app();
    assert!(!r.search_focused());
    r.press(&format!("{MAIN}-shift-k"));
    assert!(r.search_focused(), "Ctrl+Shift+K does too");
}

#[gpui::test]
fn the_keys_in_the_shortcut_list_add_items_and_open_advanced_search(cx: &mut TestAppContext) {
    let mut r = rig(cx, "menus-extra-library-keys");
    r.press(&format!("{MAIN}-n"));
    assert!(
        matches!(r.dialog(), Some(ActiveDialog::NewItem { .. })),
        "Ctrl+N opens the New Item dialog"
    );
    r.close_dialog();

    r.press(&format!("{MAIN}-shift-n"));
    assert!(
        matches!(r.dialog(), Some(ActiveDialog::AddByIdentifier)),
        "Ctrl+Shift+N adds an item by identifier"
    );
    r.close_dialog();

    r.press(&format!("{MAIN}-shift-f"));
    assert!(
        matches!(r.dialog(), Some(ActiveDialog::SavedSearchBuilder)),
        "Ctrl+Shift+F opens Advanced Search from anywhere in the window"
    );
}

#[gpui::test]
fn tab_keys_switch_and_close_tabs(cx: &mut TestAppContext) {
    let mut r = rig(cx, "menus-extra-tab-keys");
    r.state.update(r.cx, |s, cx| s.open_settings(None, cx));
    r.settle();
    r.focus_app();
    assert_eq!(r.active_tab(), ActiveTab::Settings);

    r.press(&format!("{MAIN}-1"));
    assert_eq!(
        r.active_tab(),
        ActiveTab::Library,
        "Ctrl+1 is the first tab"
    );
    r.press(&format!("{MAIN}-2"));
    assert_eq!(r.active_tab(), ActiveTab::Settings, "Ctrl+2 is the second");
    r.press(&format!("{MAIN}-1"));
    r.press(&format!("{MAIN}-9"));
    assert_eq!(
        r.active_tab(),
        ActiveTab::Settings,
        "Ctrl+9 is the last tab"
    );

    r.press(&format!("{MAIN}-tab"));
    assert_eq!(
        r.active_tab(),
        ActiveTab::Library,
        "Ctrl+Tab goes on, wrapping around"
    );
    r.press(&format!("{MAIN}-shift-tab"));
    assert_eq!(
        r.active_tab(),
        ActiveTab::Settings,
        "Ctrl+Shift+Tab goes back"
    );
    r.press(&format!("{MAIN}-pageup"));
    assert_eq!(
        r.active_tab(),
        ActiveTab::Library,
        "Ctrl+PageUp goes back too"
    );

    r.press(&format!("{MAIN}-w"));
    assert_eq!(
        r.active_tab(),
        ActiveTab::Library,
        "the library tab cannot be closed"
    );
    r.press(&format!("{MAIN}-2"));
    r.press(&format!("{MAIN}-w"));
    assert_eq!(r.active_tab(), ActiveTab::Library, "Ctrl+W closed Settings");
    assert!(!r.cx.read(|cx| r.state.read(cx).settings_open));
}
