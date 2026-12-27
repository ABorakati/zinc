//! Opening child notes from the library list.
use gpui::{AppContext as _, IntoElement, Modifiers, TestAppContext, point, px, size};
use serde_json::{Map, json};
use zn_db::db::items::{create_item, CreateItemOptions};
use zn_ui_itempane::ItemPaneView;
use zn_ui_list::ItemsPaneView;
use zn_ui_state::{AppState, GroupBy, ViewMode};
use zn_test_fixtures::{EnvIsolationGuard, TempLibraryFixture};

fn child_note_opens(cx: &mut TestAppContext, mode: ViewMode, selector: &'static str) {
    let fixture = TempLibraryFixture::empty("child-note-open").expect("fixture");
    {
        let db = fixture.open_db().expect("db");
        let mut parent = Map::new();
        parent.insert("itemType".into(), json!("book"));
        parent.insert("title".into(), json!("Parent"));
        create_item(&db, &parent, Some(1), CreateItemOptions { key: Some("PARENT01".into()), now_iso: None }).expect("parent");
        let mut note = Map::new();
        note.insert("itemType".into(), json!("note"));
        note.insert("parentItem".into(), json!("PARENT01"));
        note.insert("note".into(), json!("<div data-schema-version=\"9\"><p>A child note</p></div>"));
        create_item(&db, &note, Some(1), CreateItemOptions { key: Some("NOTE0001".into()), now_iso: None }).expect("note");
    }
    let _env = EnvIsolationGuard::enter(Some(&fixture));
    let mut app = AppState::open(Some(fixture.db_path_str().unwrap().to_owned()), false).expect("open");
    app.reload_items_sync();
    app.view_mode = mode;
    app.group_by = GroupBy::None;
    cx.update(|cx| cx.set_global(app.build_theme_tokens()));
    let state = cx.update(|cx| cx.new(|_| app));
    let pane_state = state.clone();
    let pane = cx.update(|cx| cx.new(|cx| ItemPaneView::new(pane_state, cx)));
    let list_state = state.clone();
    let (list, vcx) = cx.add_window_view(move |_, cx| ItemsPaneView::new(list_state, cx));
    state.update(vcx, |s, cx| {
        s.set_itempane_section_collapsed("notes", true);
        s.toggle_item_children("PARENT01", cx);
    });
    vcx.run_until_parked();
    let draw_list = |vcx: &mut gpui::VisualTestContext| {
        let list = list.clone();
        vcx.draw(point(px(0.), px(0.)), size(px(1000.), px(800.)), move |_, _| list.into_element());
    };
    draw_list(vcx);
    draw_list(vcx);
    let row = vcx.debug_bounds(selector).expect("child row rendered");
    vcx.simulate_click(row.center(), Modifiers::default());
    vcx.run_until_parked();
    let pane_draw = pane.clone();
    vcx.draw(point(px(0.), px(0.)), size(px(520.), px(900.)), move |_, _| pane_draw.into_element());
    assert!(vcx.debug_bounds("ip-open-note-editor").is_some(), "note editor rendered");
    assert_eq!(vcx.read(|cx| pane.read(cx).test_open_note_key()), Some("NOTE0001".to_owned()));
    assert!(vcx.read(|cx| pane.read(cx).test_is_editing()));
    assert!(!vcx.read(|cx| state.read(cx).collapsed_itempane_sections.contains("notes")));
    let next = AppState::open(Some(fixture.db_path_str().unwrap().to_owned()), false).expect("open");
    assert!(!next.collapsed_itempane_sections.contains("notes"), "open after a restart too");
    assert_eq!(vcx.read(|cx| state.read(cx).active_itempane_section.clone()), "notes");
}

#[gpui::test]
fn card_child_note_opens_in_item_pane(cx: &mut TestAppContext) {
    child_note_opens(cx, ViewMode::Cards, "card-child-row");
}

#[gpui::test]
fn table_child_note_opens_in_item_pane(cx: &mut TestAppContext) {
    child_note_opens(cx, ViewMode::Table, "table-child-row");
}
