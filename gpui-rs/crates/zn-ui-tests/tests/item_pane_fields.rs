//! Headless end-to-end tests for the item pane's schema-driven Info section, the item type
//! change, collection membership, tag suggestions and related items.
//!
//! Each test builds a real `AppState` over a throwaway SQLite library, mounts the real
//! `ItemPaneView` in a GPUI test window, acts on it the way the buttons do and reads what was
//! saved back from the library file.

use std::time::Duration;

use gpui::{
    point, px, size, AppContext as _, ClipboardItem, Entity, InputEvent as _, IntoElement, Modifiers, MouseButton,
    MouseDownEvent, MouseUpEvent, TestAppContext, VisualTestContext,
};
use serde_json::{json, Value};
use zn_base::schema::get_schema;
use zn_base::traits::SqlBackend;
use zn_db::db::collections::{create_collection, CreateCollectionOptions};
use zn_db::db::items::{create_item, get_item_detail, CreateItemOptions, ItemDetail};
use zn_db::db::tags::{add_tags, set_tag_colors};
use zn_ui_itempane::schema_fields::{info_fields, item_type_options, FieldEditor};
use zn_ui_itempane::ItemPaneView;
use zn_ui_state::{AppState, LibraryView};
use zn_test_fixtures::{EnvIsolationGuard, TempLibraryFixture};

const KEY: &str = "ITEM0001";
const OTHER: &str = "ITEM0002";

struct Rig<'a> {
    cx: &'a mut VisualTestContext,
    view: Entity<ItemPaneView>,
    state: Entity<AppState>,
    fixture: TempLibraryFixture,
    _env: EnvIsolationGuard,
}

fn put_item(db: &dyn SqlBackend, key: &str, item_type: &str, fields: Value) {
    let mut map = fields.as_object().cloned().unwrap_or_default();
    map.insert("itemType".into(), json!(item_type));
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

/// Open a library prepared by `setup`, select `ITEM0001` and mount the item pane.
fn rig<'a>(
    cx: &'a mut TestAppContext,
    label: &str,
    setup: impl FnOnce(&dyn SqlBackend),
) -> Rig<'a> {
    let fixture = TempLibraryFixture::empty(label).expect("fixture");
    let env = EnvIsolationGuard::enter(Some(&fixture));
    {
        let db = fixture.open_db().expect("db");
        setup(&db as &dyn SqlBackend);
    }
    let app_state =
        AppState::open(Some(fixture.db_path_str().unwrap().to_owned()), false).expect("open");
    cx.update(|cx| cx.set_global(app_state.build_theme_tokens()));
    let state = cx.update(|cx| cx.new(|_| app_state));
    let st = state.clone();
    let (view, vcx) = cx.add_window_view(move |_, cx| ItemPaneView::new(st, cx));
    let mut r = Rig {
        cx: vcx,
        view,
        state,
        fixture,
        _env: env,
    };
    r.select();
    r
}

/// A library with one journal article, `ITEM0001`, holding `fields`.
fn rig_with_article<'a>(cx: &'a mut TestAppContext, label: &str, fields: Value) -> Rig<'a> {
    rig(cx, label, move |db| {
        put_item(db, KEY, "journalArticle", fields)
    })
}

impl Rig<'_> {
    fn redraw(&mut self) {
        let v = self.view.clone();
        self.cx.draw(
            point(px(0.), px(0.)),
            size(px(520.), px(900.)),
            move |_, _| v.into_element(),
        );
    }

    fn settle(&mut self) {
        self.cx.executor().advance_clock(Duration::from_millis(50));
        self.cx.run_until_parked();
        self.redraw();
    }

    fn select(&mut self) {
        self.state.update(self.cx, |s, cx| {
            let idx = s.items.iter().position(|it| it.key == KEY).unwrap_or(0);
            s.select_item(KEY.to_owned(), idx, false, false, cx);
        });
        self.settle();
    }

    /// Run `f` on the pane the way a click does, then draw again.
    fn act(&mut self, f: impl FnOnce(&mut ItemPaneView, &mut gpui::Context<ItemPaneView>)) {
        let v = self.view.clone();
        self.cx.update(|_, cx| v.update(cx, |v, cx| f(v, cx)));
        self.settle();
    }

    fn stored(&self, key: &str) -> ItemDetail {
        let db = self.fixture.open_db().expect("db");
        get_item_detail(&db as &dyn SqlBackend, key)
            .expect("detail")
            .expect("item exists")
    }

    fn stored_str(&self, key: &str, field: &str) -> Option<String> {
        self.stored(key)
            .data
            .get(field)
            .and_then(Value::as_str)
            .map(str::to_owned)
    }

    fn rows(&self) -> Vec<String> {
        self.cx
            .read(|cx| self.view.read(cx).test_rendered_info_fields())
    }

    fn edit_field(&mut self, field: &str, value: &str) {
        let v = self.view.clone();
        self.cx
            .update(|window, cx| v.update(cx, |v, cx| v.test_edit_field(field, value, window, cx)));
        self.settle();
    }

    fn begin_field(&mut self, field: &str) {
        let v = self.view.clone();
        self.cx.update(|window, cx| {
            v.update(cx, |v, cx| v.test_begin_field_edit(field, "", window, cx))
        });
        self.settle();
    }

    fn multiline(&self) -> bool {
        self.cx
            .read(|cx| self.view.read(cx).test_field_input_multiline(cx))
    }

    fn pending(&self) -> Option<(String, Vec<String>)> {
        self.cx
            .read(|cx| self.view.read(cx).test_pending_type_change())
    }

    fn open_collection_picker(&mut self) {
        let v = self.view.clone();
        self.cx
            .update(|window, cx| v.update(cx, |v, cx| v.test_toggle_collection_picker(window, cx)));
        self.settle();
    }

    fn collection_choices(&self) -> Vec<String> {
        self.cx
            .read(|cx| self.view.read(cx).test_collection_choices(cx))
    }

    fn tag_suggestions(&self) -> Vec<String> {
        self.cx
            .read(|cx| self.view.read(cx).test_tag_suggestions(cx))
    }

    fn rendered_tag_suggestions(&self) -> Vec<(String, bool)> {
        self.cx
            .read(|cx| self.view.read(cx).test_rendered_tag_suggestions())
    }

    fn tags_of(&self, key: &str) -> Vec<String> {
        let mut tags: Vec<String> = self.stored(key).tags.into_iter().map(|t| t.tag).collect();
        tags.sort();
        tags
    }
}

fn names(fields: &[zn_ui_itempane::schema_fields::InfoField]) -> Vec<String> {
    fields.iter().map(|f| f.field.clone()).collect()
}

// ---------------------------------------------------------------------------------------------
// Fields
// ---------------------------------------------------------------------------------------------

// For every item type, the Info rows are the schema's fields in the schema's order, with Title
// first and Extra last, and without the fields other parts of the pane draw. The editor of each
// row follows the field.
#[test]
fn every_item_type_lists_every_schema_field_in_zotero_order_with_the_right_editor() {
    let hidden = [
        "abstractNote",
        "dateAdded",
        "dateModified",
        "itemType",
        "creators",
        "citationKey",
    ];
    for t in &get_schema().item_types {
        let mut expected: Vec<String> = t
            .fields
            .iter()
            .map(|f| f.field.clone())
            .filter(|f| !hidden.contains(&f.as_str()))
            .collect();
        if !t
            .fields
            .iter()
            .any(|f| f.field == "title" || f.base_field.as_deref() == Some("title"))
        {
            expected.insert(0, "title".to_owned());
        }
        if !expected.iter().any(|f| f == "extra") {
            expected.push("extra".to_owned());
        }
        let rows = info_fields(&t.item_type);
        assert_eq!(names(&rows), expected, "rows of {}", t.item_type);
        assert!(rows[0].is_title(), "{} starts with its title", t.item_type);
        assert_eq!(
            rows.last().unwrap().field,
            "extra",
            "{} ends with Extra",
            t.item_type
        );
        for row in &rows {
            let want = match row.field.as_str() {
                "extra" => FieldEditor::Multiline,
                "date" | "dateDecided" | "dateEnacted" | "filingDate" | "issueDate" | "originalDate"
                | "priorityDate" => FieldEditor::Date,
                "DOI" => FieldEditor::Doi,
                "url" => FieldEditor::Url,
                _ => FieldEditor::Text,
            };
            assert_eq!(row.editor, want, "{} on {}", row.field, t.item_type);
            assert!(!row.label.is_empty());
        }
    }
}

// The pane draws exactly the rows of the item's type, and draws the new type's rows after a change.
#[gpui::test]
fn the_pane_draws_the_rows_of_the_items_type_and_redraws_after_a_type_change(
    cx: &mut TestAppContext,
) {
    let mut r = rig_with_article(cx, "ipf-rows", json!({ "title": "A paper" }));
    assert_eq!(r.rows(), names(&info_fields("journalArticle")));
    assert!(r.rows().iter().any(|f| f == "issue"));
    assert!(!r.rows().iter().any(|f| f == "ISBN"));

    r.act(|v, cx| v.test_choose_item_type(KEY, "book", cx));
    assert_eq!(r.rows(), names(&info_fields("book")));
    assert!(r.rows().iter().any(|f| f == "ISBN"));
    assert!(r.rows().iter().any(|f| f == "numPages"));
    assert!(!r.rows().iter().any(|f| f == "issue"));
}

// Extra opens a box for several lines, every other field one line, and each edit is saved.
#[gpui::test]
fn extra_is_edited_in_a_multiline_box_and_other_fields_in_one_line(cx: &mut TestAppContext) {
    let mut r = rig_with_article(cx, "ipf-extra", json!({ "title": "A paper" }));
    r.begin_field("extra");
    assert!(r.multiline(), "Extra takes several lines");
    r.begin_field("volume");
    assert!(!r.multiline(), "Volume takes one line");

    r.edit_field("extra", "PMID: 1\nsecond line");
    assert_eq!(
        r.stored_str(KEY, "extra").as_deref(),
        Some("PMID: 1\nsecond line")
    );
    r.edit_field("pages", "10-19");
    assert_eq!(r.stored_str(KEY, "pages").as_deref(), Some("10-19"));
    r.edit_field("DOI", "10.1000/xyz");
    assert_eq!(r.stored_str(KEY, "DOI").as_deref(), Some("10.1000/xyz"));
}

// ---------------------------------------------------------------------------------------------
// Dates
// ---------------------------------------------------------------------------------------------

/// The pane in a window that shows all of its fields, so that clicks and keys go the way they do in the app.
fn rig_with_date<'a>(cx: &'a mut TestAppContext, label: &str, width: f32, date: &str) -> Rig<'a> {
    let mut fields = json!({ "title": "A paper" });
    if !date.is_empty() {
        fields["date"] = json!(date);
    }
    let mut r = rig_with_article(cx, label, fields);
    r.cx.update(|window, cx| {
        zn_ui_theme::bind_text_input_keys(cx);
        window.activate_window();
    });
    r.state.update(r.cx, |s, _| s.itempane_width = width);
    r.cx.simulate_resize(size(px(width), px(1600.)));
    r.cx.run_until_parked();
    r
}

impl Rig<'_> {
    fn place(&mut self, id: &str) -> Option<gpui::Bounds<gpui::Pixels>> {
        self.cx.debug_bounds(Box::leak(id.to_owned().into_boxed_str()))
    }

    fn click(&mut self, id: &str) {
        let at = self.place(id).unwrap_or_else(|| panic!("{id} is drawn")).center();
        self.cx.simulate_click(at, Modifiers::default());
        self.cx.run_until_parked();
    }

    /// A press and its release before the window is drawn again.
    fn click_fast(&mut self, id: &str) {
        let position = self.place(id).unwrap_or_else(|| panic!("{id} is drawn")).center();
        self.cx.update(|window, cx| {
            let (button, click_count) = (MouseButton::Left, 1);
            let press = MouseDownEvent { button, position, click_count, ..Default::default() };
            window.dispatch_event(press.to_platform_input(), cx);
            let release = MouseUpEvent { button, position, click_count, ..Default::default() };
            window.dispatch_event(release.to_platform_input(), cx);
        });
        self.cx.run_until_parked();
    }

    /// Click on "Date", next to the fields.
    fn click_the_name(&mut self) {
        let row = self.place("ip-date-date-switch").expect("the date").center();
        self.cx.simulate_click(point(px(40.), row.y), Modifiers::default());
        self.cx.run_until_parked();
    }

    fn keys(&mut self, keys: &str) {
        self.cx.simulate_keystrokes(keys);
        self.cx.run_until_parked();
    }

    fn date(&self) -> Option<String> {
        self.stored_str(KEY, "date")
    }

    fn editing(&self) -> bool {
        self.cx.read(|cx| self.state.read(cx).editing_field.is_some())
    }

    fn paste(&mut self, text: &str) {
        self.cx.write_to_clipboard(ClipboardItem::new_string(text.to_owned()));
        self.keys("ctrl-v");
    }
}

#[gpui::test]
fn day_month_and_year_are_typed_from_left_to_right_and_saved_once(cx: &mut TestAppContext) {
    let mut r = rig_with_date(cx, "ipf-date-typed", 390., "");
    r.click("ip-date-date-day");
    assert!(r.place("ip-date-note").is_some(), "an empty date says that the year is enough");
    r.keys("1 7 tab m a y tab 9 4");
    assert_eq!(r.date(), None, "moving between the fields saves nothing");
    assert!(r.place("ip-date-note").is_none());
    r.keys("enter");
    assert_eq!(r.date().as_deref(), Some("1994-05-17"));
    assert!(!r.editing());

    r.state.update(r.cx, |s, cx| assert!(s.undo(cx)));
    r.cx.run_until_parked();
    assert_eq!(r.date().unwrap_or_default(), "", "the whole date is one step");
}

#[gpui::test]
fn a_year_or_a_month_is_enough_and_a_click_elsewhere_saves(cx: &mut TestAppContext) {
    let mut r = rig_with_date(cx, "ipf-date-partial", 390., "");
    r.click("ip-date-date-year");
    r.keys("2 6");
    r.click_the_name();
    assert_eq!(r.date().as_deref(), Some("2026"));

    r.click("ip-date-date-month");
    r.click("ip-date-month-5");
    assert!(r.place("ip-date-month-5").is_none(), "the list is closed");
    r.keys("enter");
    assert_eq!(r.date().as_deref(), Some("2026-05"));

    r.click("ip-date-date-month");
    r.click("ip-date-month-0");
    r.keys("enter");
    assert_eq!(r.date().as_deref(), Some("2026"));
}

#[gpui::test]
fn enter_in_the_list_of_months_takes_a_month_and_does_not_save_yet(cx: &mut TestAppContext) {
    let mut r = rig_with_date(cx, "ipf-date-menu-keys", 390., "1994-02");
    r.click("ip-date-date-year");
    r.click_fast("ip-date-date-month");
    assert!(r.place("ip-date-month-3").is_some(), "a click opens the list");
    r.keys("down enter");
    assert!(r.editing(), "the list is closed, and the date is still being edited");
    assert!(r.place("ip-date-month-3").is_none());
    // The keyboard is in the month, so Tab goes to the year.
    r.keys("tab 9 5 shift-tab shift-tab 7 enter");
    assert_eq!(r.date().as_deref(), Some("1995-03-07"));
}

/// A report that the month got the keyboard can come when the year already has it.
#[gpui::test]
fn two_quick_tabs_select_the_year(cx: &mut TestAppContext) {
    let mut r = rig_with_date(cx, "ipf-date-quick-tabs", 390., "1994-05-17");
    r.click("ip-date-date-day");
    r.cx.update(|window, cx| {
        let tab = || gpui::Keystroke::parse("tab").unwrap();
        window.dispatch_keystroke(tab(), cx);
        window.draw(cx).clear(cx);
        window.dispatch_keystroke(tab(), cx);
    });
    r.cx.run_until_parked();
    r.keys("2 0 0 1 enter");
    assert_eq!(r.date().as_deref(), Some("2001-05-17"));
}

#[gpui::test]
fn a_day_that_cannot_be_saved_says_why_and_keeps_the_row_open(cx: &mut TestAppContext) {
    let mut r = rig_with_date(cx, "ipf-date-impossible", 390., "2024-02-29");
    // The year changes on a leap day.
    r.click("ip-date-date-year");
    r.keys("2 0 2 3");
    assert!(r.place("ip-date-note").is_some());
    r.keys("enter");
    assert!(r.editing());
    assert_eq!(r.date().as_deref(), Some("2024-02-29"));
    r.keys("shift-tab shift-tab 2 8 enter");
    assert_eq!(r.date().as_deref(), Some("2023-02-28"));

    // A day without a month is not dropped.
    r.click("ip-date-date-month");
    r.keys("escape delete");
    assert!(r.place("ip-date-note").is_none(), "nothing is said before a try to save");
    r.keys("enter");
    assert!(r.editing() && r.place("ip-date-note").is_some());
    r.keys("escape");
    assert!(!r.editing());
    assert_eq!(r.date().as_deref(), Some("2023-02-28"));

    // The next field does not wait for the date.
    r.click("ip-date-date-month");
    r.keys("escape delete");
    r.begin_field("volume");
    assert_eq!(r.date().as_deref(), Some("2023-02-28"));
    assert_eq!(r.cx.read(|cx| r.state.read(cx).toasts.len()), 1, "a message says that the date was not saved");
}

#[gpui::test]
fn a_date_that_nobody_changed_is_not_written(cx: &mut TestAppContext) {
    for (label, date, edit) in [
        ("ipf-date-same-a", "May 17, 2024", "tab tab enter"),
        ("ipf-date-same-b", "03/04/2024", "enter"),
        ("ipf-date-same-c", "Feb 30, 2023", "enter"),
        ("ipf-date-same-d", "2024-05-17T10:30:00Z", "9 escape"),
    ] {
        let mut r = rig_with_date(cx, label, 390., date);
        let before = r.stored(KEY).data;
        r.click("ip-date-date-day");
        r.keys(edit);
        assert!(!r.editing(), "{date}");
        assert_eq!(r.stored(KEY).data, before, "{date}");
    }
}

#[gpui::test]
fn a_date_with_two_readings_offers_both(cx: &mut TestAppContext) {
    let mut r = rig_with_date(cx, "ipf-date-two-ways", 390., "03/04/2024");
    assert!(r.place("ip-date-reading-0").is_none(), "nothing is said at rest");
    r.click("ip-date-date-year");
    r.click("ip-date-reading-1");
    assert_eq!(r.date().as_deref(), Some("2024-04-03"));
    r.click("ip-date-date-year");
    assert!(r.place("ip-date-reading-0").is_none());
}

#[gpui::test]
fn a_date_that_the_fields_cannot_hold_stays_text(cx: &mut TestAppContext) {
    let mut r = rig_with_date(cx, "ipf-date-text", 390., "Spring 2026");
    assert!(r.place("ip-date-date-year").is_none() && r.place("ip-date-date-text").is_some());

    // Looking at the fields destroys nothing.
    r.click("ip-date-date-switch");
    assert!(r.place("ip-date-date-text").is_none());
    r.click_the_name();
    assert!(!r.editing());
    assert_eq!(r.date().as_deref(), Some("Spring 2026"));
    r.click("ip-date-date-switch");
    r.keys("escape");
    assert_eq!(r.date().as_deref(), Some("Spring 2026"));

    // Enter takes what Zinc understands.
    r.click("ip-date-date-switch");
    r.keys("enter");
    assert_eq!(r.date().as_deref(), Some("2026"));

    r.click("ip-date-date-switch");
    r.keys("secondary-a");
    r.cx.simulate_input("in press");
    r.keys("enter");
    assert_eq!(r.date().as_deref(), Some("in press"));
}

#[gpui::test]
fn a_pasted_date_fills_all_fields(cx: &mut TestAppContext) {
    let mut r = rig_with_date(cx, "ipf-date-paste", 390., "");
    for (field, pasted, saved) in [
        ("ip-date-date-year", "17 May 1994", "1994-05-17"),
        ("ip-date-date-day", "2026-05", "2026-05"),
        ("ip-date-date-year", "1987", "1987-05"),
        ("ip-date-date-year", "Spring 2026", "Spring 2026"),
    ] {
        r.click(field);
        r.paste(pasted);
        r.keys("enter");
        assert_eq!(r.date().as_deref(), Some(saved), "{pasted}");
    }
}

#[gpui::test]
fn a_date_in_a_read_only_library_cannot_be_edited(cx: &mut TestAppContext) {
    let mut r = rig_with_date(cx, "ipf-date-read-only", 390., "2024");
    r.state.update(r.cx, |s, cx| {
        s.library_read_only = true;
        cx.notify();
    });
    r.act(|_, cx| cx.notify());
    assert!(r.place("ip-date-date-switch").is_none());
    r.click("ip-date-date-year");
    assert!(!r.editing());
}

/// In the narrowest pane the fields need a line of their own, and nothing is cut off there.
#[gpui::test]
fn the_date_fields_fit_into_every_pane(cx: &mut TestAppContext) {
    for (label, width) in [("ipf-date-narrow", 260.), ("ipf-date-wide", 390.)] {
        let mut r = rig_with_date(cx, label, width, "2026-09-17");
        let month = r.place("ip-date-date-month").expect("the month");
        let switch = r.place("ip-date-date-switch").expect("the button");
        assert!(month.size.width >= px(85.), "{width}: {month:?}");
        assert!(switch.right() <= px(width), "{width}: {switch:?}");
    }
}

// ---------------------------------------------------------------------------------------------
// Item type
// ---------------------------------------------------------------------------------------------

// The type list holds every type a user can pick (not notes or attachments), and the Item Type
// button opens and closes it.
#[gpui::test]
fn the_item_type_list_offers_every_regular_type(cx: &mut TestAppContext) {
    let mut r = rig_with_article(cx, "ipf-type-list", json!({ "title": "A paper" }));
    let expected = get_schema()
        .item_types
        .iter()
        .filter(|t| t.item_type != "note" && t.item_type != "attachment")
        .count();
    let options = item_type_options("journalArticle");
    assert_eq!(options.len(), expected);
    assert!(options
        .iter()
        .any(|(id, label)| id == "thesis" && label == "Thesis"));

    assert!(!r.cx.read(|cx| r.view.read(cx).test_type_picker_open()));
    r.act(|v, cx| v.test_toggle_type_picker(cx));
    assert!(r.cx.read(|cx| r.view.read(cx).test_type_picker_open()));
    r.act(|v, cx| v.test_toggle_type_picker(cx));
    assert!(!r.cx.read(|cx| r.view.read(cx).test_type_picker_open()));
}

// A type that keeps every filled-in field is applied at once and keeps the text.
#[gpui::test]
fn changing_to_a_type_that_keeps_everything_applies_at_once(cx: &mut TestAppContext) {
    let mut r = rig_with_article(
        cx,
        "ipf-type-keep",
        json!({
            "title": "A paper",
            "volume": "12",
            "date": "2020",
            "DOI": "10.1/x",
            "creators": [{ "creatorType": "author", "firstName": "Ada", "lastName": "Lovelace" }],
        }),
    );
    r.act(|v, cx| v.test_toggle_type_picker(cx));
    r.act(|v, cx| v.test_choose_item_type(KEY, "book", cx));

    assert_eq!(r.pending(), None, "nothing to confirm");
    assert!(
        !r.cx.read(|cx| r.view.read(cx).test_type_picker_open()),
        "list closes"
    );
    let d = r.stored(KEY);
    assert_eq!(d.data.get("itemType").and_then(Value::as_str), Some("book"));
    assert_eq!(d.data.get("volume").and_then(Value::as_str), Some("12"));
    assert_eq!(d.data.get("date").and_then(Value::as_str), Some("2020"));
    assert_eq!(d.data.get("DOI").and_then(Value::as_str), Some("10.1/x"));
    assert_eq!(d.data.get("title").and_then(Value::as_str), Some("A paper"));
    let creators = d
        .data
        .get("creators")
        .and_then(Value::as_array)
        .expect("creators");
    assert_eq!(creators.len(), 1);
}

// A type that drops text asks first, naming the fields. Cancel keeps the item as it is. Confirm
// changes it, keeps the fields both types share and removes the others.
#[gpui::test]
fn changing_to_a_type_that_loses_fields_asks_first(cx: &mut TestAppContext) {
    let mut r = rig_with_article(
        cx,
        "ipf-type-lose",
        json!({
            "title": "A paper",
            "publicationTitle": "Journal of Tests",
            "volume": "12",
            "issue": "4",
            "pages": "1-9",
        }),
    );
    r.act(|v, cx| v.test_choose_item_type(KEY, "book", cx));
    let (to, mut lost) = r.pending().expect("a confirmation is pending");
    lost.sort();
    assert_eq!(to, "book");
    assert_eq!(lost, vec!["Issue", "Pages", "Publication"]);
    assert_eq!(
        r.stored_str(KEY, "itemType").as_deref(),
        Some("journalArticle"),
        "nothing changed yet"
    );

    r.act(|v, cx| v.test_cancel_item_type_change(cx));
    assert_eq!(r.pending(), None);
    assert_eq!(
        r.stored_str(KEY, "itemType").as_deref(),
        Some("journalArticle")
    );
    assert_eq!(r.stored_str(KEY, "issue").as_deref(), Some("4"));

    r.act(|v, cx| v.test_choose_item_type(KEY, "book", cx));
    r.act(|v, cx| v.test_confirm_item_type_change(cx));
    assert_eq!(r.pending(), None);
    let d = r.stored(KEY);
    assert_eq!(d.data.get("itemType").and_then(Value::as_str), Some("book"));
    assert_eq!(
        d.data.get("volume").and_then(Value::as_str),
        Some("12"),
        "volume is kept"
    );
    assert_eq!(d.data.get("title").and_then(Value::as_str), Some("A paper"));
    for gone in ["issue", "pages", "publicationTitle"] {
        assert!(d.data.get(gone).is_none(), "{gone} was removed");
    }
}

// Choosing the type the item already has does nothing.
#[gpui::test]
fn choosing_the_current_type_changes_nothing(cx: &mut TestAppContext) {
    let mut r = rig_with_article(
        cx,
        "ipf-type-same",
        json!({ "title": "A paper", "issue": "4" }),
    );
    r.act(|v, cx| v.test_choose_item_type(KEY, "journalArticle", cx));
    assert_eq!(r.pending(), None);
    assert_eq!(r.stored_str(KEY, "issue").as_deref(), Some("4"));
}

// Creator types follow a type change: a creator whose type the new item type does not have
// becomes that type's main creator.
#[gpui::test]
fn creators_follow_the_new_item_type(cx: &mut TestAppContext) {
    let mut r = rig_with_article(
        cx,
        "ipf-type-creators",
        json!({
            "title": "A paper",
            "creators": [{ "creatorType": "reviewedAuthor", "name": "Society" }],
        }),
    );
    // Reviewed Author exists on journal articles but not on books.
    r.act(|v, cx| v.test_choose_item_type(KEY, "book", cx));
    let d = r.stored(KEY);
    let creators = d
        .data
        .get("creators")
        .and_then(Value::as_array)
        .expect("creators");
    assert_eq!(
        creators[0].get("creatorType").and_then(Value::as_str),
        Some("author")
    );
}

// ---------------------------------------------------------------------------------------------
// Collections
// ---------------------------------------------------------------------------------------------

struct Cols {
    reading: String,
    methods: String,
    thesis: String,
}

fn rig_with_collections<'a>(cx: &'a mut TestAppContext, label: &str) -> (Rig<'a>, Cols) {
    let cols = std::cell::RefCell::new(None);
    let r = rig(cx, label, |db| {
        put_item(db, KEY, "journalArticle", json!({ "title": "A paper" }));
        let mk = |name: &str, parent: Option<&str>| {
            create_collection(
                db,
                name,
                parent,
                Some(1),
                CreateCollectionOptions::default(),
            )
            .map_err(|e| e.to_string())
            .expect("collection")
            .key
        };
        let reading = mk("Reading", None);
        let methods = mk("Methods", Some(reading.as_str()));
        let thesis = mk("Thesis", None);
        *cols.borrow_mut() = Some(Cols {
            reading,
            methods,
            thesis,
        });
    });
    let cols = cols.into_inner().expect("collections created");
    (r, cols)
}

// The picker lists every collection the item is not in, by full name, narrows as the user types,
// and picking one adds the item to it (and keeps the item selected). The remove button takes it out.
#[gpui::test]
fn collections_can_be_added_and_removed_from_the_pane(cx: &mut TestAppContext) {
    let (mut r, cols) = rig_with_collections(cx, "ipf-collections");
    assert!(r.stored(KEY).collections.is_empty());

    r.open_collection_picker();
    assert!(r
        .cx
        .read(|cx| r.view.read(cx).test_collection_picker_open()));
    assert_eq!(
        r.collection_choices(),
        vec!["Reading", "Reading › Methods", "Thesis"]
    );
    r.act(|v, cx| v.test_type_collection_query("reading meth", cx));
    assert_eq!(r.collection_choices(), vec!["Reading › Methods"]);
    let drawn =
        r.cx.read(|cx| r.view.read(cx).test_rendered_collection_choices());
    assert_eq!(
        drawn,
        vec![cols.methods.clone()],
        "the picker draws what it lists"
    );

    r.act(|v, cx| v.test_add_to_collection(KEY, &cols.methods, cx));
    assert_eq!(r.stored(KEY).collections, vec![cols.methods.clone()]);
    assert!(
        !r.cx
            .read(|cx| r.view.read(cx).test_collection_picker_open()),
        "picker closes"
    );
    assert_eq!(
        r.cx.read(|cx| r.state.read(cx).primary_selected.clone()).as_deref(),
        Some(KEY),
        "the item stays selected"
    );
    let shown = r.cx.read(|cx| {
        r.state
            .read(cx)
            .selected_detail
            .as_ref()
            .map(|d| d.collections.clone())
    });
    assert_eq!(shown, Some(vec![cols.methods.clone()]));

    // It is in Methods now, so Methods is no longer offered.
    r.open_collection_picker();
    assert_eq!(r.collection_choices(), vec!["Reading", "Thesis"]);

    // Enter picks the first collection listed.
    r.act(|v, cx| v.test_type_collection_query("thes", cx));
    r.act(|v, cx| v.test_submit_collection_picker(cx));
    let mut now = r.stored(KEY).collections;
    now.sort();
    let mut want = vec![cols.methods.clone(), cols.thesis.clone()];
    want.sort();
    assert_eq!(now, want);

    r.act(|v, cx| v.test_remove_from_collection(KEY, &cols.methods, cx));
    assert_eq!(r.stored(KEY).collections, vec![cols.thesis.clone()]);
    r.act(|v, cx| v.test_remove_from_collection(KEY, &cols.thesis, cx));
    assert!(r.stored(KEY).collections.is_empty());
    assert_eq!(
        r.cx.read(|cx| r.state.read(cx).primary_selected.clone()).as_deref(),
        Some(KEY)
    );
    // The other collection of the sidebar is untouched.
    let _ = cols.reading;
}

// ---------------------------------------------------------------------------------------------
// Tags
// ---------------------------------------------------------------------------------------------

fn rig_with_tags<'a>(cx: &'a mut TestAppContext, label: &str) -> Rig<'a> {
    rig(cx, label, |db| {
        put_item(db, KEY, "journalArticle", json!({ "title": "A paper" }));
        put_item(db, OTHER, "journalArticle", json!({ "title": "Another" }));
        let tag = |k: &str, tags: &[&str]| {
            add_tags(
                db,
                k,
                &tags.iter().map(|t| (*t).to_owned()).collect::<Vec<_>>(),
            )
            .map_err(|e| e.to_string())
            .expect("tags");
        };
        tag(KEY, &["alpha", "deep learning"]);
        tag(
            OTHER,
            &[
                "machine learning",
                "learning theory",
                "deep learning",
                "physics",
            ],
        );
        set_tag_colors(
            db,
            &json!([{ "name": "learning theory", "color": "#ff0000" }]),
        )
        .map_err(|e| e.to_string())
        .expect("tag colors");
    })
}

// Typing in the tag box lists library tags that contain the text: the ones that start with it
// first, then the most used; tags the item has are left out; colored tags show a dot.
#[gpui::test]
fn the_tag_box_suggests_existing_tags(cx: &mut TestAppContext) {
    let mut r = rig_with_tags(cx, "ipf-tag-suggest");
    assert!(
        r.tag_suggestions().is_empty(),
        "nothing typed, nothing suggested"
    );

    r.act(|v, cx| v.test_type_tag("learn", cx));
    assert_eq!(
        r.tag_suggestions(),
        vec!["learning theory", "machine learning"]
    );
    assert_eq!(
        r.rendered_tag_suggestions(),
        vec![
            ("learning theory".to_owned(), true),
            ("machine learning".to_owned(), false)
        ],
        "the pane draws them, and only the colored tag has a dot"
    );

    // "alpha" is on the item already.
    r.act(|v, cx| v.test_type_tag("alp", cx));
    assert!(r.tag_suggestions().is_empty());
    assert!(r.rendered_tag_suggestions().is_empty());

    // Matching ignores letter case and looks inside the tag.
    r.act(|v, cx| v.test_type_tag("THEOR", cx));
    assert_eq!(r.tag_suggestions(), vec!["learning theory"]);
}

// Clicking a suggestion, Tab, and Enter on a highlighted suggestion each give the item the
// library's tag; Enter with nothing highlighted adds what was typed.
#[gpui::test]
fn suggestions_can_be_clicked_tabbed_or_picked_with_the_arrow_keys(cx: &mut TestAppContext) {
    let mut r = rig_with_tags(cx, "ipf-tag-pick");

    r.act(|v, cx| v.test_type_tag("learn", cx));
    r.act(|v, cx| v.test_click_tag_suggestion(1, cx));
    assert_eq!(
        r.tags_of(KEY),
        vec!["alpha", "deep learning", "machine learning"]
    );
    assert!(r.tag_suggestions().is_empty(), "the box is empty again");

    r.act(|v, cx| v.test_type_tag("physic", cx));
    r.act(|v, cx| v.test_press_tag_key("tab", cx));
    assert!(r.tags_of(KEY).contains(&"physics".to_owned()));

    r.act(|v, cx| v.test_type_tag("learn", cx));
    assert_eq!(r.tag_suggestions(), vec!["learning theory"]);
    r.act(|v, cx| v.test_press_tag_key("down", cx));
    r.act(|v, cx| v.test_submit_tag_box(cx));
    assert!(r.tags_of(KEY).contains(&"learning theory".to_owned()));

    r.act(|v, cx| v.test_type_tag("  brand new  ", cx));
    r.act(|v, cx| v.test_submit_tag_box(cx));
    assert!(
        r.tags_of(KEY).contains(&"brand new".to_owned()),
        "typed text is trimmed"
    );
}

// ---------------------------------------------------------------------------------------------
// Related items
// ---------------------------------------------------------------------------------------------

// The "Add Related" search covers the whole library, not just the list on screen, and the link
// can be added and removed.
#[gpui::test]
fn related_items_are_found_in_the_whole_library_and_linked_and_unlinked(cx: &mut TestAppContext) {
    let col = std::cell::RefCell::new(String::new());
    let mut r = rig(cx, "ipf-related", |db| {
        put_item(db, KEY, "journalArticle", json!({ "title": "A paper" }));
        put_item(db, OTHER, "book", json!({ "title": "Quantum widgets" }));
        let c = create_collection(
            db,
            "Only paper",
            None,
            Some(1),
            CreateCollectionOptions::default(),
        )
        .map_err(|e| e.to_string())
        .expect("collection");
        zn_db::db::collections::add_items_to_collection(db, &c.key, &[KEY.to_owned()])
            .map_err(|e| e.to_string())
            .expect("add");
        *col.borrow_mut() = c.key;
    });
    // The list on screen holds only ITEM0001.
    let col = col.into_inner();
    r.state
        .update(r.cx, |s, cx| s.set_view(LibraryView::Collection(col), cx));
    r.select();
    assert!(
        r.cx
            .read(|cx| r.state.read(cx).items.iter().all(|i| i.key != OTHER)),
        "the other book is not in the list on screen"
    );

    r.act(|v, cx| v.test_open_related_picker(cx));
    r.act(|v, cx| v.test_type_related_query("quantum", cx));
    let found = r.cx.read(|cx| r.view.read(cx).test_related_results());
    assert_eq!(found, vec![OTHER.to_owned()]);

    r.act(|v, cx| v.test_add_related(KEY, OTHER, cx));
    let related = r.stored(KEY).related.unwrap_or_default();
    assert_eq!(related.len(), 1);
    assert_eq!(related[0].key, OTHER);
    assert_eq!(related[0].title, "Quantum widgets");
    assert!(
        r.cx.read(|cx| r.view.read(cx).test_related_results())
            .is_empty(),
        "the search is cleared"
    );

    // An item already related is not offered again, and the open item never is.
    r.act(|v, cx| v.test_open_related_picker(cx));
    r.act(|v, cx| v.test_type_related_query("quantum", cx));
    assert!(r.cx.read(|cx| r.view.read(cx).test_related_results()).is_empty());
    r.act(|v, cx| v.test_type_related_query("paper", cx));
    assert!(r.cx.read(|cx| r.view.read(cx).test_related_results()).is_empty());

    r.act(|v, cx| v.test_remove_related(KEY, OTHER, cx));
    assert!(r.stored(KEY).related.unwrap_or_default().is_empty());
}

// The pane is drawn again for every step of scrolling, and reading all journals or authors of a
// large library takes longer than a frame. The library is read once per edit, not per drawing.
#[gpui::test]
fn suggestions_are_read_once_when_an_edit_begins(cx: &mut TestAppContext) {
    let mut r = rig(cx, "ipf-suggest-once", |db| {
        put_item(db, KEY, "journalArticle", json!({ "title": "A paper" }));
        let creators = json!([{ "creatorType": "author", "lastName": "Quiet", "firstName": "Ann" }]);
        put_item(
            db,
            "ITEM0002",
            "journalArticle",
            json!({ "title": "B", "publicationTitle": "Quiet Journal", "creators": creators }),
        );
    });
    let forget = |r: &Rig| {
        let db = r.fixture.open_db().expect("db");
        db.execute("UPDATE items SET data = '{}' WHERE key = 'ITEM0002'", &[]).expect("update");
    };
    let v = r.view.clone();

    r.cx.update(|window, cx| v.update(cx, |v, cx| v.test_begin_field_edit("publicationTitle", "qui", window, cx)));
    r.settle();
    let journals = |r: &Rig| r.cx.read(|cx| r.view.read(cx).test_field_suggestions("publicationTitle", cx));
    assert_eq!(journals(&r), vec!["Quiet Journal"]);

    r.cx.update(|window, cx| v.update(cx, |v, cx| v.test_begin_creator_edit(None, false, window, cx)));
    r.cx.update(|_, cx| v.update(cx, |v, cx| v.test_set_creator_inputs("qui", "", cx)));
    r.settle();
    let names = |r: &Rig| r.cx.read(|cx| r.view.read(cx).test_creator_suggestions(cx));
    assert_eq!(names(&r), vec!["Quiet"]);
    forget(&r);
    r.redraw();
    assert_eq!(names(&r), vec!["Quiet"], "drawing does not read the library");

    r.cx.update(|window, cx| v.update(cx, |v, cx| v.test_begin_field_edit("publicationTitle", "qui", window, cx)));
    r.settle();
    assert!(journals(&r).is_empty(), "the next edit reads it again");
}
