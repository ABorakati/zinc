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
    ActiveDialog, ActiveTab, AppState, AttachForm, ExtraState, ItemMenuEntry, LibraryView, PersistedPrefs,
    PopupMenuItem, ReaderTabInfo,
};
use zn_test_fixtures::{EnvIsolationGuard, TempLibraryFixture};
use zn_ui_tests::ZnTestHarness;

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

/// Files whose key starts with `GONE` are not on this computer.
fn seed_attachment(fixture: &TempLibraryFixture, key: &str, parent: &str, link_mode: &str, content_type: &str) {
    let data = json!({"linkMode": link_mode, "contentType": content_type});
    seed_item(fixture, key, "attachment", key, data, OLD, 0, Some(parent));
    let file = fixture.dir.join(format!("{key}.bin"));
    if !key.starts_with("GONE") {
        std::fs::write(&file, key).expect("write the file");
    }
    let path = match link_mode {
        "linked_url" => SqlValue::Null,
        _ => SqlValue::Text(file.to_string_lossy().into_owned()),
    };
    let text = |s: &str| SqlValue::Text(s.to_owned());
    let db = fixture.open_db().expect("open fixture");
    db.execute(
        "INSERT INTO attachments(item_key, link_mode, content_type, path) VALUES(?, ?, ?, ?)",
        &[text(key), text(link_mode), text(content_type), path],
    )
    .expect("insert attachment");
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
        .map(|m| labels(m.active_items()))
        .unwrap_or_default()
}

/// Choose the entry of the open menu with this label, as a click does. An entry that is not at the
/// top level is reached through "More ›".
fn click(h: &ZnTestHarness, cx: &mut gpui::App, label: &str) {
    if label != "More ›"
        && !menu_labels(h, cx).iter().any(|l| l == label)
        && menu_labels(h, cx).iter().any(|l| l == "More ›")
    {
        click(h, cx, "More ›");
    }
    let (action, disabled) = {
        let st = h.state.read(cx);
        let menu = st.open_menu.as_ref().expect("a menu is open");
        menu.active_items()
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
                    labels(menu.active_items())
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

#[gpui::test]
fn item_menu_keeps_the_entries_the_old_app_had_at_the_top_level_or_in_more(
    cx: &mut TestAppContext,
) {
    let fixture = TempLibraryFixture::empty("menus-extra-entries").expect("fixture");
    seed_three(&fixture);
    crate::run_test_app_with_fixture(cx, fixture, |fixture, cx| {
        let h = ZnTestHarness::from_fixture(fixture, cx).expect("open fixture");
        open_menu_for(&h, cx, ALPHA);
        let top = menu_labels(&h, cx);
        for want in [
            "View Online",
            "Add to collection ›",
            "Create Bibliography from Items…",
            "Export Item…",
            "More ›",
        ] {
            assert!(top.iter().any(|l| l == want), "missing \"{want}\" in {top:?}");
        }
        click(&h, cx, "More ›");
        let more = menu_labels(&h, cx);
        for want in [
            "Locate ›",
            "References…",
            "Mark as Read",
            "Mark as Unread",
            "Show in collection… ›",
            "Show in My Publications",
        ] {
            assert!(more.iter().any(|l| l == want), "missing \"{want}\" in {more:?}");
        }
    });
}

#[gpui::test]
fn open_goes_to_the_link_then_the_doi_and_says_when_there_is_nothing(cx: &mut TestAppContext) {
    let fixture = TempLibraryFixture::empty("menus-extra-open").expect("fixture");
    seed_three(&fixture);
    crate::run_test_app_with_fixture(cx, fixture, |fixture, cx| {
        let h = ZnTestHarness::from_fixture(fixture, cx).expect("open fixture");
        let seen = capture_urls(&h, cx);

        open_menu_for(&h, cx, ALPHA);
        click(&h, cx, "View Online");
        open_menu_for(&h, cx, BETA);
        click(&h, cx, "View Online");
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

#[gpui::test]
fn locate_submenu_follows_the_engine_list_and_the_list_is_kept(cx: &mut TestAppContext) {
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
    crate::run_test_app_with_fixture(cx, fixture, |fixture, cx| {
        let h = ZnTestHarness::from_fixture(fixture, cx).expect("open fixture");
        let seen = capture_urls(&h, cx);

        open_menu_for(&h, cx, ALPHA);
        click(&h, cx, "Locate ›");
        assert_eq!(
            menu_labels(&h, cx),
            [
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
            .active_items()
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

        // Popping the Locate popout returns to its parent menu (More ›).
        assert!(h.state.update(cx, |st, cx| st.pop_menu_submenu(cx)));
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

#[gpui::test]
fn engines_import_from_zotero_by_name(cx: &mut TestAppContext) {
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
    crate::run_test_app_with_fixture(cx, fixture, move |fixture, cx| {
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

#[gpui::test]
fn collection_entries_add_show_and_tick(cx: &mut TestAppContext) {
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
    crate::run_test_app_with_fixture(cx, fixture, move |fixture, cx| {
        let h = ZnTestHarness::from_fixture(fixture, cx).expect("open fixture");

        // The tree: a collection with subcollections opens a cascading popout that starts with itself.
        open_menu_for(&h, cx, ALPHA);
        click(&h, cx, "Add to collection ›");
        assert_eq!(menu_labels(&h, cx), ["Parent ›", "Solo"]);
        let solo_row = h
            .state
            .read(cx)
            .open_menu
            .as_ref()
            .unwrap()
            .active_items()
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
        assert_eq!(menu_labels(&h, cx), ["Parent", "Child"]);
        assert_eq!(
            h.state.read(cx).open_menu.as_ref().unwrap().submenus.len(),
            2,
            "nested collection submenu cascades two levels deep while keeping parents open"
        );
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
        assert_eq!(menu_labels(&h, cx), ["Child", "Solo"]);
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
        click(&h, cx, "More ›");
        let greyed = h
            .state
            .read(cx)
            .open_menu
            .as_ref()
            .unwrap()
            .active_items()
            .iter()
            .any(|i| matches!(i, PopupMenuItem::Action { label, disabled: true, .. } if label == "Show in collection… ›"));
        assert!(greyed);
    });
}

#[gpui::test]
fn read_marks_my_publications_export_and_references_entries_act(cx: &mut TestAppContext) {
    let fixture = TempLibraryFixture::empty("menus-extra-acts").expect("fixture");
    seed_three(&fixture);
    crate::run_test_app_with_fixture(cx, fixture, |fixture, cx| {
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
        click(&h, cx, "More ›");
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

#[gpui::test]
fn read_state_follows_the_old_rule_and_format(cx: &mut TestAppContext) {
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
    crate::run_test_app_with_fixture(cx, fixture, |fixture, cx| {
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

#[gpui::test]
fn read_state_survives_a_restart(cx: &mut TestAppContext) {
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
    crate::run_test_app_with_fixture(cx, fixture, |fixture, cx| {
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

#[gpui::test]
fn tag_rename_and_delete_reach_child_trashed_and_over_five_thousand_items(
    cx: &mut TestAppContext,
) {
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
    crate::run_test_app_with_fixture(cx, fixture, |fixture, cx| {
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

#[gpui::test]
fn tab_functions_walk_library_documents_and_settings(cx: &mut TestAppContext) {
    let fixture = TempLibraryFixture::empty("menus-extra-tabs-state").expect("fixture");
    crate::run_test_app_with_fixture(cx, fixture, |fixture, cx| {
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

// ---------------------------------------------------------------- the shorter, customisable menu

/// The entries of a menu as a list of labels, with "-" for a divider.
fn shape(items: &[PopupMenuItem]) -> Vec<String> {
    items
        .iter()
        .map(|i| match i {
            PopupMenuItem::Action { label, .. } => label.clone(),
            PopupMenuItem::Heading(text) => format!("# {text}"),
            PopupMenuItem::Separator => "-".to_owned(),
        })
        .collect()
}

fn menu_shape(h: &ZnTestHarness, cx: &mut gpui::App) -> Vec<String> {
    h.state
        .read(cx)
        .open_menu
        .as_ref()
        .map(|m| shape(m.active_items()))
        .unwrap_or_default()
}

fn strs(items: &[&str]) -> Vec<String> {
    items.iter().map(|s| (*s).to_owned()).collect()
}

#[gpui::test]
fn default_item_menu_has_exactly_zotero_s_groups_and_a_more_submenu(cx: &mut TestAppContext) {
    let fixture = TempLibraryFixture::empty("menus-extra-default-shape").expect("fixture");
    seed_three(&fixture);
    seed_item(
        &fixture,
        "NOTE0001",
        "note",
        "A loose note",
        json!({}),
        OLD,
        0,
        None,
    );
    crate::run_test_app_with_fixture(cx, fixture, |fixture, cx| {
        let h = ZnTestHarness::from_fixture(fixture, cx).expect("open fixture");

        // A regular item: open, attach, collect and copy, then the Trash, then More.
        open_menu_for(&h, cx, ALPHA);
        assert_eq!(
            menu_shape(&h, cx),
            strs(&[
                "View Online",
                "Show File",
                "-",
                "Add Note",
                "Add Attachment ›",
                "Find full text",
                "Find Reference Updates…",
                "-",
                "Add to collection ›",
                "Duplicate Item",
                "-",
                "Copy Citation",
                "Copy Bibliography",
                "Create Bibliography from Items…",
                "Export Item…",
                "-",
                "Move to Trash",
                "-",
                "More ›",
            ])
        );

        // A loose note can be given a parent, but takes no notes, attachments or full text.
        open_menu_for(&h, cx, "NOTE0001");
        let note = menu_shape(&h, cx);
        assert!(note.contains(&"Create Parent Item…".to_owned()), "{note:?}");
        for gone in ["Add Note", "Add Attachment ›", "Find full text"] {
            assert!(!note.contains(&gone.to_owned()), "{gone} for a note: {note:?}");
        }
    });
}

#[gpui::test]
fn everything_the_old_menu_offered_is_still_reachable(cx: &mut TestAppContext) {
    let fixture = TempLibraryFixture::empty("menus-extra-reachable").expect("fixture");
    seed_three(&fixture);
    crate::run_test_app_with_fixture(cx, fixture, |fixture, cx| {
        let h = ZnTestHarness::from_fixture(fixture, cx).expect("open fixture");
        open_menu_for(&h, cx, ALPHA);
        let mut reachable = menu_labels(&h, cx);
        click(&h, cx, "More ›");
        let more = menu_shape(&h, cx);
        reachable.extend(menu_labels(&h, cx));
        for want in [
            "View Online",
            "Locate ›",
            "References…",
            "Copy Citation",
            "Copy Bibliography",
            "Drag / Quick Copy Citation",
            "Copy DOI",
            "Copy Link",
            "Mark as Read",
            "Mark as Unread",
            "Show in collection… ›",
            "Add to collection ›",
            "Show in My Publications",
            "Create Bibliography from Items…",
            "Export Item…",
            "Find full text",
            "Pin Better BibTeX Citekey",
            "Copy Citation Key",
            "Refresh Citation Key",
            "Duplicate Item",
            "Show File",
            "Move Files to Folder…",
            "Copy Files to Folder…",
            "Convert Linked Files to Stored Files",
            "Attach Newest File from Folder",
            "Star Item",
            "Move to Trash",
        ] {
            assert!(reachable.iter().any(|l| l == want), "\"{want}\" is not reachable: {reachable:?}");
        }
        // More opens as a cascading popout without a Back row and ends with the way to Settings.
        assert!(!more.contains(&"‹ Back".to_owned()), "cascading popouts have no Back item");
        assert_eq!(more.last().map(String::as_str), Some("Customise menu…"));
        // The things that stay at the top level are not repeated inside More.
        for top_level in ["Show File", "Duplicate Item", "Move to Trash", "Export Item…"] {
            assert!(!more.contains(&top_level.to_owned()), "{top_level} twice");
        }

        click(&h, cx, "Customise menu…");
        let st = h.state.read(cx);
        assert!(st.settings_open && st.settings_section == "general");
    });
}

#[gpui::test]
fn rename_file_renames_the_main_file_of_one_paper(cx: &mut TestAppContext) {
    const WORD: &str = "application/msword";
    const MANY: &str = "MENUD004";
    const GONE: &str = "MENUE005";
    let fixture = TempLibraryFixture::empty("menus-extra-rename-main").expect("fixture");
    seed_three(&fixture);
    seed_item(&fixture, MANY, "book", "Two Word files", json!({}), OLD, 0, None);
    seed_item(&fixture, GONE, "book", "A file on another computer", json!({}), OLD, 0, None);
    for (key, parent, link_mode, content_type) in [
        ("FILEA001", ALPHA, "imported_file", WORD),
        ("LINKA002", ALPHA, "linked_url", "text/html"),
        ("FILEB001", BETA, "imported_file", WORD),
        ("FILEB002", BETA, "imported_file", "application/epub+zip"),
        ("FILEB003", BETA, "linked_file", "application/pdf"),
        ("GONEB000", BETA, "imported_file", "application/pdf"),
        ("GONEE001", GONE, "imported_file", "application/pdf"),
        ("FILED001", MANY, "imported_file", WORD),
        ("FILED002", MANY, "imported_file", WORD),
    ] {
        seed_attachment(&fixture, key, parent, link_mode, content_type);
    }
    crate::run_test_app_with_fixture(cx, fixture, |fixture, cx| {
        let h = ZnTestHarness::from_fixture(fixture, cx).expect("open fixture");
        for (selected, file) in [
            (vec![ALPHA], Some("FILEA001")),
            (vec![BETA], Some("FILEB003")),
            (vec![MANY], None),
            (vec![BARE], None),
            (vec![BETA, BARE], None),
            (vec![GONE], Some("GONEE001")),
        ] {
            h.state.update(cx, |st, _| {
                st.selected_keys = selected.iter().map(|key| (*key).to_owned()).collect();
                st.primary_selected = st.selected_keys.first().cloned();
            });
            open_menu_for(&h, cx, selected[0]);
            click(&h, cx, "More ›");
            let labels = menu_labels(&h, cx);
            let renames: Vec<&str> = labels.iter().map(String::as_str).filter(|label| label.starts_with("Rename")).collect();
            let expected: &[&str] = match file {
                Some(_) => &["Rename Main File…", "Rename Main File from Metadata"],
                None if selected.len() > 1 => &["Rename Main Files from Metadata"],
                None => &[],
            };
            assert_eq!(renames, expected, "{selected:?}");
            let Some(file) = file else { continue };
            let menu = h.state.read(cx).open_menu.as_ref().expect("a menu is open");
            let grey = menu.active_items().iter().filter(
                |entry| matches!(entry, PopupMenuItem::Action { label, disabled: true, .. } if expected.contains(&label.as_str())),
            );
            let disabled = grey.count() > 0;
            assert_eq!(disabled, file.starts_with("GONE"), "{file}");
            if !disabled {
                click(&h, cx, "Rename Main File…");
                match &h.state.read(cx).open_dialog {
                    Some(zn_ui_state::ActiveDialog::RenameAttachmentFile { keys, current_name }) => {
                        assert_eq!((keys.as_slice(), current_name), (&[file.to_owned()][..], &format!("{file}.bin")));
                    }
                    other => panic!("expected the dialog, got {other:?}"),
                }
                h.state.update(cx, |st, _| st.open_dialog = None);
            }
        }
    });
}

#[gpui::test]
fn trash_and_selection_conditions_still_apply(cx: &mut TestAppContext) {
    let fixture = TempLibraryFixture::empty("menus-extra-conditions").expect("fixture");
    seed_three(&fixture);
    seed_item(&fixture, "GONE0001", "book", "Thrown away", json!({}), OLD, 1, None);
    crate::run_test_app_with_fixture(cx, fixture, |fixture, cx| {
        let h = ZnTestHarness::from_fixture(fixture, cx).expect("open fixture");

        // In the Trash: Restore and Delete Permanently take the place of Move to Trash.
        h.state
            .update(cx, |st, cx| st.set_view(LibraryView::Trash, cx));
        open_menu_for(&h, cx, "GONE0001");
        let top = menu_labels(&h, cx);
        assert!(top.contains(&"Restore from Trash".to_owned()), "{top:?}");
        assert!(top.contains(&"Delete Permanently…".to_owned()), "{top:?}");
        for gone in ["Move to Trash", "Duplicate Item", "Add Note", "Add Attachment ›", "Show File"] {
            assert!(!top.contains(&gone.to_owned()), "{gone} in the Trash: {top:?}");
        }

        // Several items: the plural labels and the merge entry (inside More).
        h.state
            .update(cx, |st, cx| st.set_view(LibraryView::MyLibrary, cx));
        h.state.update(cx, |st, _| {
            st.selected_keys = vec![ALPHA.to_owned(), BETA.to_owned()];
            st.primary_selected = Some(ALPHA.to_owned());
        });
        open_menu_for(&h, cx, ALPHA);
        let top = menu_labels(&h, cx);
        assert!(top.contains(&"Duplicate Items".to_owned()), "{top:?}");
        assert!(top.contains(&"Move 2 Items to Trash".to_owned()), "{top:?}");
        assert!(top.contains(&"Export 2 Items…".to_owned()), "{top:?}");
        for gone in ["Add Note", "Add Attachment ›"] {
            assert!(!top.contains(&gone.to_owned()), "{gone} for two items: {top:?}");
        }
        click(&h, cx, "More ›");
        assert!(menu_labels(&h, cx).contains(&"Merge Items…".to_owned()));
    });
}

#[gpui::test]
fn add_note_and_add_attachment_act_on_the_item(cx: &mut TestAppContext) {
    let fixture = TempLibraryFixture::empty("menus-extra-add-note").expect("fixture");
    seed_three(&fixture);
    crate::run_test_app_with_fixture(cx, fixture, |fixture, cx| {
        let h = ZnTestHarness::from_fixture(fixture, cx).expect("open fixture");

        open_menu_for(&h, cx, BETA);
        click(&h, cx, "Add Note");
        {
            let st = h.state.read(cx);
            assert_eq!(st.primary_selected.as_deref(), Some(BETA), "the item is selected");
            assert!(st.editing_note_key.is_some(), "the new note opens for typing");
        }
        let db = fixture.open_db().expect("open fixture");
        let detail = get_item_detail(&db, BETA).expect("detail").expect("item");
        assert_eq!(
            detail.children.iter().filter(|c| c.item_type == "note").count(),
            1,
            "a child note was added"
        );

        open_menu_for(&h, cx, BETA);
        click(&h, cx, "Add Attachment ›");
        assert_eq!(
            menu_labels(&h, cx),
            ["Attach File…", "Link to File…", "Attach Link to URI…"]
        );
        click(&h, cx, "Attach Link to URI…");
        assert_eq!(
            h.state.read(cx).pending_attach_form,
            Some((BETA.to_owned(), AttachForm::WebLink)),
            "the item pane is asked for the link form"
        );
        open_menu_for(&h, cx, BETA);
        click(&h, cx, "Add Attachment ›");
        click(&h, cx, "Attach File…");
        assert_eq!(
            h.state.read(cx).pending_attach_form,
            Some((BETA.to_owned(), AttachForm::StoredFile))
        );
    });
}

#[gpui::test]
fn hiding_and_reordering_entries_changes_the_menu_and_is_saved(cx: &mut TestAppContext) {
    let fixture = TempLibraryFixture::empty("menus-extra-customise").expect("fixture");
    seed_three(&fixture);
    crate::run_test_app_with_fixture(cx, fixture, |fixture, cx| {
        let h = ZnTestHarness::from_fixture(fixture, cx).expect("open fixture");
        open_menu_for(&h, cx, ALPHA);
        let default_shape = menu_shape(&h, cx);

        h.state.update(cx, |st, cx| {
            // Copy Bibliography goes into More, Mark as Read / Unread comes out, and Export
            // moves above Create Bibliography.
            st.set_item_menu_entry_shown(ItemMenuEntry::CopyBibliography, false, cx);
            st.set_item_menu_entry_shown(ItemMenuEntry::MarkRead, true, cx);
            st.move_item_menu_entry(ItemMenuEntry::Export, -1, cx);
        });
        open_menu_for(&h, cx, ALPHA);
        let changed = menu_shape(&h, cx);
        assert_eq!(
            changed,
            strs(&[
                "View Online",
                "Show File",
                "-",
                "Add Note",
                "Add Attachment ›",
                "Find full text",
                "Find Reference Updates…",
                "-",
                "Add to collection ›",
                "Duplicate Item",
                "-",
                "Mark as Read",
                "Mark as Unread",
                "-",
                "Copy Citation",
                "Export Item…",
                "Create Bibliography from Items…",
                "-",
                "Move to Trash",
                "-",
                "More ›",
            ])
        );
        click(&h, cx, "More ›");
        assert!(
            menu_labels(&h, cx).contains(&"Copy Bibliography".to_owned()),
            "a hidden entry is inside More"
        );
        assert!(
            !menu_labels(&h, cx).contains(&"Mark as Read".to_owned()),
            "an entry moved up is no longer inside More"
        );

        // The choice is in the preferences file and survives reopening the library.
        let layout = h.state.read(cx).item_menu.clone();
        let saved: PersistedPrefs = serde_json::from_str(
            &std::fs::read_to_string(zn_ui_state::backend::prefs_path().expect("prefs path"))
                .expect("prefs file written"),
        )
        .expect("valid prefs JSON");
        assert_eq!(
            zn_ui_state::ItemMenuLayout::from_prefs(&saved.item_menu_order, &saved.item_menu_switches),
            layout
        );
        let reopened = ZnTestHarness::from_fixture(fixture, cx).expect("reopen the library");
        assert_eq!(reopened.state.read(cx).item_menu, layout);
        open_menu_for(&reopened, cx, ALPHA);
        assert_eq!(menu_shape(&reopened, cx), changed);

        // Restore default.
        h.state
            .update(cx, |st, cx| st.restore_default_item_menu(cx));
        open_menu_for(&h, cx, ALPHA);
        assert_eq!(menu_shape(&h, cx), default_shape);
        let saved: PersistedPrefs = serde_json::from_str(
            &std::fs::read_to_string(zn_ui_state::backend::prefs_path().expect("prefs path"))
                .expect("prefs file written"),
        )
        .expect("valid prefs JSON");
        assert!(saved.item_menu_order.is_empty() && saved.item_menu_switches.is_empty());
        let reopened = ZnTestHarness::from_fixture(fixture, cx).expect("reopen the library");
        assert!(reopened.state.read(cx).item_menu.is_default());
    });
}

#[gpui::test]
fn the_popup_never_grows_past_the_window_and_scrolls_when_it_must(cx: &mut TestAppContext) {
    let fixture = TempLibraryFixture::empty("menus-extra-popup-height").expect("fixture");
    seed_three(&fixture);
    crate::run_test_app_with_fixture(cx, fixture, |fixture, cx| {
        let h = ZnTestHarness::from_fixture(fixture, cx).expect("open fixture");
        open_menu_for(&h, cx, ALPHA);
        click(&h, cx, "More ›");
        let items = h
            .state
            .read(cx)
            .open_menu
            .as_ref()
            .unwrap()
            .active_items()
            .to_vec();
        let full = zn_ui_state::full_height(&items, 1.0);
        assert!(full > 400.0, "More is a long menu ({full}px)");
        for window_h in [260.0_f32, 420.0, 600.0, 900.0] {
            for click_y in [0.0, 40.0, window_h / 2.0, window_h - 20.0, window_h + 50.0] {
                let width = zn_ui_state::menu_width(260., &items, 1.0);
                let at = zn_ui_state::place_menu(30., click_y, width, full, (1000., window_h));
                assert!(
                    at.top >= 8.0 - 0.01 && at.top + at.height <= window_h - 8.0 + 0.01,
                    "menu {at:?} leaves a {window_h}px window (click at {click_y})"
                );
                assert_eq!(at.scrolls, full > at.height + 0.5);
                if window_h - 16.0 < full {
                    assert!(at.scrolls, "a {full}px menu must scroll in {window_h}px");
                }
            }
        }
    });
}

/// The popup in a real window: arrow keys, Home and End move the highlight and the menu scrolls
/// so that the highlighted entry stays inside it.
#[gpui::test]
fn arrow_keys_highlight_entries_and_scroll_them_into_view(cx: &mut TestAppContext) {
    let mut r = rig(cx, "menus-extra-popup-keys");
    let rows: Vec<PopupMenuItem> = (0..60)
        .map(|i| PopupMenuItem::Action {
            label: format!("Row {i}"),
            icon: None,
            shortcut: None,
            checked: false,
            danger: false,
            disabled: i == 1,
            action: zn_ui_state::MenuAction::Noop,
        })
        .collect();
    r.state.update(r.cx, |s, cx| {
        s.open_popup_menu(point(px(20.), px(20.)), 260., rows, cx)
    });
    r.settle();
    r.settle();
    let highlight = |r: &Rig| r.cx.read(|cx| r.state.read(cx).open_menu.as_ref().and_then(|m| m.highlight));
    let overlay = r.cx.read(|cx| r.app.read(cx).test_overlay_host().clone());
    let scroll = |r: &Rig| r.cx.read(|cx| overlay.read(cx).menu_scroll_state());
    assert_eq!(highlight(&r), None);
    let (top, max) = scroll(&r);
    assert!(top == 0.0 && max > 0.0, "a 60-entry menu scrolls inside the window ({top}, {max})");

    r.press("down");
    assert_eq!(highlight(&r), Some(0));
    r.press("down");
    assert_eq!(highlight(&r), Some(2), "a greyed-out entry is skipped");

    for _ in 0..40 {
        r.press("down");
    }
    assert_eq!(highlight(&r), Some(42));
    r.settle();
    let (scrolled, _) = scroll(&r);
    assert!(scrolled > 0.0, "the menu followed the highlight down");
    let (row, view) = r
        .cx
        .read(|cx| overlay.read(cx).menu_entry_bounds(42))
        .expect("the highlighted entry was laid out");
    assert!(
        f32::from(row.top()) - scrolled >= f32::from(view.top()) - 1.0
            && f32::from(row.bottom()) - scrolled <= f32::from(view.bottom()) + 1.0,
        "entry 42 ({row:?}) is inside the menu ({view:?}) when scrolled by {scrolled}"
    );

    r.press("end");
    assert_eq!(highlight(&r), Some(59));
    r.settle();
    let (bottom, max) = scroll(&r);
    assert!((bottom - max).abs() < 1.0, "End scrolls to the bottom ({bottom} of {max})");

    r.press("home");
    assert_eq!(highlight(&r), Some(0));
    r.settle();
    assert_eq!(scroll(&r).0, 0.0, "Home scrolls back to the top");

    r.press("up");
    assert_eq!(highlight(&r), Some(59), "Up from the first entry wraps to the last");
}

/// A menu that fits the window shows every entry, the last one ("More ›") included: the rows are
/// drawn exactly as tall as the menu was sized for, so nothing is cut off at the bottom.
#[gpui::test]
fn a_menu_that_fits_shows_its_last_entry_whole(cx: &mut TestAppContext) {
    let mut r = rig(cx, "menus-extra-popup-fits");
    let action = |label: &str| PopupMenuItem::Action {
        label: label.to_owned(),
        icon: Some("file-text".to_owned()),
        shortcut: None,
        checked: false,
        danger: false,
        disabled: false,
        action: zn_ui_state::MenuAction::Noop,
    };
    let mut rows = Vec::new();
    for group in [2, 3, 2, 4, 1] {
        for i in 0..group {
            rows.push(action(&format!("Entry {i}")));
        }
        rows.push(PopupMenuItem::Separator);
    }
    rows.push(action("More ›"));
    let last = rows.len() - 1;
    r.state.update(r.cx, |s, cx| {
        s.open_popup_menu(point(px(20.), px(20.)), 260., rows, cx)
    });
    r.settle();
    r.settle();
    let overlay = r.cx.read(|cx| r.app.read(cx).test_overlay_host().clone());
    let (_, max) = r.cx.read(|cx| overlay.read(cx).menu_scroll_state());
    assert_eq!(max, 0.0, "the menu fits, so it does not scroll");
    let (row, view) = r
        .cx
        .read(|cx| overlay.read(cx).menu_entry_bounds(last))
        .expect("the last entry was laid out");
    assert!(
        f32::from(row.bottom()) <= f32::from(view.bottom()) + 0.5,
        "the last entry ends inside the menu ({row:?} in {view:?})"
    );
}

/// A menu too long for the window keeps its last group (here "Customise menu…") pinned below the
/// scrolling part: it is on screen without scrolling, and stays there when the menu scrolls.
#[gpui::test]
fn a_long_menu_keeps_its_last_group_on_screen_and_shows_a_scrollbar(cx: &mut TestAppContext) {
    let mut r = rig(cx, "menus-extra-popup-footer");
    let action = |label: String| PopupMenuItem::Action {
        label,
        icon: None,
        shortcut: None,
        checked: false,
        danger: false,
        disabled: false,
        action: zn_ui_state::MenuAction::Noop,
    };
    let mut rows: Vec<PopupMenuItem> = (0..60).map(|i| action(format!("Row {i}"))).collect();
    rows.push(PopupMenuItem::Separator);
    rows.push(action("Customise menu…".to_owned()));
    let last = rows.len() - 1;
    r.state.update(r.cx, |s, cx| {
        s.open_popup_menu(point(px(20.), px(20.)), 260., rows, cx)
    });
    r.settle();
    r.settle();
    let overlay = r.cx.read(|cx| r.app.read(cx).test_overlay_host().clone());
    let window_h = r.cx.update(|window, _| f32::from(window.viewport_size().height));
    let on_screen = |r: &Rig, index: usize| {
        let (row, view) = r
            .cx
            .read(|cx| overlay.read(cx).menu_entry_bounds(index))
            .expect("the entry was laid out");
        f32::from(row.top()) >= f32::from(view.top()) - 1.0
            && f32::from(row.bottom()) <= f32::from(view.bottom()) + 1.0
            && f32::from(row.bottom()) <= window_h
    };
    let (top, max) = r.cx.read(|cx| overlay.read(cx).menu_scroll_state());
    assert!(top == 0.0 && max > 0.0, "the menu scrolls ({top}, {max})");
    assert!(on_screen(&r, last), "the pinned entry shows before any scrolling");

    r.press("end");
    r.press("up");
    r.press("up");
    r.settle();
    let (scrolled, _) = r.cx.read(|cx| overlay.read(cx).menu_scroll_state());
    assert!(scrolled > 0.0, "the rows above scrolled");
    assert!(on_screen(&r, last), "the pinned entry stays on screen while the rows scroll");
}

/// Enter/Right opens a cascading popout submenu beside its parent panel; Left closes it.
#[gpui::test]
fn enter_and_left_work_in_the_item_menu(cx: &mut TestAppContext) {
    let mut r = rig(cx, "menus-extra-popup-enter");
    r.state.update(r.cx, |s, cx| {
        let item = s.items.iter().find(|i| i.key == ALPHA).cloned().unwrap();
        let entries = zn_ui_list::item_context_menu(s, &item);
        s.open_popup_menu(point(px(20.), px(20.)), 260., entries, cx);
    });
    r.settle();
    let overlay = r.cx.read(|cx| r.app.read(cx).test_overlay_host().clone());
    assert_eq!(r.cx.read(|cx| overlay.read(cx).menu_panel_placements().len()), 1);

    r.press("end");
    r.press("enter");
    r.settle();
    let labels_now = |r: &Rig| {
        r.cx.read(|cx| {
            r.state
                .read(cx)
                .open_menu
                .as_ref()
                .map(|m| labels(m.active_items()))
                .unwrap_or_default()
        })
    };
    let root_labels = r.cx.read(|cx| {
        r.state
            .read(cx)
            .open_menu
            .as_ref()
            .map(|m| labels(&m.items))
            .unwrap_or_default()
    });
    assert!(
        root_labels.contains(&"More ›".to_owned()),
        "parent menu stays open while submenu pops out"
    );
    let more = labels_now(&r);
    assert!(
        !more.contains(&"‹ Back".to_owned()),
        "cascading popout submenu does not replace parent with Back"
    );
    assert!(more.contains(&"Customise menu…".to_owned()));

    let placements = r.cx.read(|cx| overlay.read(cx).menu_panel_placements());
    assert_eq!(
        placements.len(),
        2,
        "root menu and cascading popout submenu render simultaneously"
    );
    assert!(
        placements[1].left >= placements[0].left + placements[0].width - zn_ui_state::SUBMENU_OVERLAP - 0.5,
        "submenu opens beside the parent panel: root={:?}, sub={:?}",
        placements[0],
        placements[1]
    );

    r.press("left");
    r.settle();
    assert_eq!(
        r.cx.read(|cx| overlay.read(cx).menu_panel_placements().len()),
        1,
        "Left closes the popout submenu"
    );
    assert!(labels_now(&r).contains(&"More ›".to_owned()), "Left returns focus to parent");
}

/// Clicking Locate in the item pane opens a floating popup menu (never an inline expanding div).
#[gpui::test]
fn item_pane_locate_opens_floating_popup_menu(cx: &mut TestAppContext) {
    let fixture = TempLibraryFixture::empty("menus-extra-ip-locate").expect("fixture");
    seed_three(&fixture);
    crate::run_test_app_with_fixture(cx, fixture, |fixture, cx| {
        let h = ZnTestHarness::from_fixture(fixture, cx).expect("open fixture");
        h.state.update(cx, |st, cx| {
            st.select_item(ALPHA.to_owned(), 0, false, false, cx);
            let detail = st.selected_detail.clone();
            let items = st.locate_menu_items(detail.as_ref());
            st.open_popup_menu(point(px(600.), px(90.)), 240., items, cx);
        });
        let st = h.state.read(cx);
        let menu = st.open_menu.as_ref().expect("Locate opens a floating popup menu");
        assert!(menu.submenus.is_empty());
        assert_eq!(
            labels(&menu.items),
            ["View Online", "Library Lookup", "Show File", "Google Scholar"]
        );
    });
}
