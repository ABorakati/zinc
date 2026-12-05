//! The tag selector's "Display Automatic" switch: tags that only importers and translators added
//! (Zotero's tag type 1) are hidden while it is off, coloured tags stay, and the choice is kept
//! when the library is opened again. Every test uses a throwaway library and config folder.

use gpui::AppContext as _;
use serde_json::json;
use zn_base::traits::{SqlBackend, SqlValue};
use zn_db::db::items::{create_item, CreateItemOptions};
use zn_db::db::tags::{add_tags, set_tag_colors};
use zn_ui_state::{AppState, MenuAction};
use zn_ui_tests::{run_headless_gpui_with_fixture, TempLibraryFixture};

fn put_item(db: &dyn SqlBackend, key: &str) {
    let mut map = json!({ "itemType": "journalArticle", "title": key })
        .as_object()
        .cloned()
        .unwrap_or_default();
    map.insert("itemType".into(), json!("journalArticle"));
    create_item(
        db,
        &map,
        Some(1),
        CreateItemOptions {
            key: Some(key.to_owned()),
            now_iso: None,
        },
    )
    .map_err(|e| e.to_string())
    .expect("create item");
}

fn make_automatic(db: &dyn SqlBackend, key: &str, tag: &str) {
    db.execute(
        "UPDATE item_tags SET type = 1 WHERE item_key = ? AND tag = ?",
        &[SqlValue::Text(key.to_owned()), SqlValue::Text(tag.to_owned())],
    )
    .map_err(|e| e.to_string())
    .expect("mark automatic");
}

/// Two items. "Manual" is typed by hand, "Imported" is automatic everywhere, "Mixed" is automatic on
/// one item and typed on the other, and "Red import" is automatic but has a colour.
fn fixture(label: &str) -> TempLibraryFixture {
    let fixture = TempLibraryFixture::empty(label).expect("fixture");
    {
        let db = fixture.open_db().expect("db");
        let db: &dyn SqlBackend = &db;
        put_item(db, "ITEM0001");
        put_item(db, "ITEM0002");
        let tags = |names: &[&str]| names.iter().map(|n| n.to_string()).collect::<Vec<_>>();
        add_tags(db, "ITEM0001", &tags(&["Manual", "Imported", "Mixed", "Red import"])).unwrap();
        add_tags(db, "ITEM0002", &tags(&["Mixed", "Imported"])).unwrap();
        for tag in ["Imported", "Red import"] {
            make_automatic(db, "ITEM0001", tag);
        }
        make_automatic(db, "ITEM0002", "Imported");
        make_automatic(db, "ITEM0001", "Mixed");
        set_tag_colors(db, &json!([{ "name": "Red import", "color": "#ff0000" }])).unwrap();
    }
    fixture
}

fn open(fixture: &TempLibraryFixture) -> AppState {
    let mut s = AppState::open(Some(fixture.db_path_str().unwrap().to_owned()), false)
        .expect("open library");
    s.tags_section_open = true;
    s.reload_all_sync();
    s
}

fn names(s: &AppState) -> Vec<String> {
    s.visible_tags().into_iter().map(|t| t.tag).collect()
}

#[test]
#[cfg_attr(target_os = "macos", ignore = "GPUI's macOS platform must start on the main thread")]
fn display_automatic_on_lists_every_tag() {
    run_headless_gpui_with_fixture(fixture("auto-tags-on"), |fixture, _cx| {
        let mut s = open(fixture);
        s.show_auto_tags = true;
        let mut all = names(&s);
        all.sort();
        assert_eq!(all, ["Imported", "Manual", "Mixed", "Red import"]);
    });
}

#[test]
#[cfg_attr(target_os = "macos", ignore = "GPUI's macOS platform must start on the main thread")]
fn display_automatic_off_hides_only_tags_that_are_automatic_everywhere() {
    run_headless_gpui_with_fixture(fixture("auto-tags-off"), |fixture, _cx| {
        let mut s = open(fixture);
        s.show_auto_tags = false;
        let mut shown = names(&s);
        shown.sort();
        // "Imported" is automatic on every item and has no colour, so it goes. "Mixed" is typed by
        // hand on one item, and "Red import" has a colour, so both stay.
        assert_eq!(shown, ["Manual", "Mixed", "Red import"]);
        // The full list used for tag suggestions is not filtered.
        assert!(s.tags.iter().any(|t| t.tag == "Imported"));
    });
}

#[test]
#[cfg_attr(target_os = "macos", ignore = "GPUI's macOS platform must start on the main thread")]
fn the_tags_menu_switch_flips_the_list_and_survives_reopening() {
    run_headless_gpui_with_fixture(fixture("auto-tags-persist"), |fixture, cx| {
        {
            let state = cx.new(|_| open(fixture));
            state.update(cx, |s, cx| {
                assert!(s.show_auto_tags, "Display Automatic starts on");
                s.run_menu_action(MenuAction::ToggleShowAutoTags, cx);
                assert!(!s.show_auto_tags);
                assert!(!names(s).contains(&"Imported".to_owned()));
                s.run_menu_action(MenuAction::ToggleShowAutoTags, cx);
                assert!(names(s).contains(&"Imported".to_owned()));
                s.run_menu_action(MenuAction::ToggleShowAutoTags, cx);
            });
        }
        let s = open(fixture);
        assert!(!s.show_auto_tags, "the choice is remembered");
        assert!(!names(&s).contains(&"Imported".to_owned()));
        assert!(names(&s).contains(&"Manual".to_owned()));
    });
}
