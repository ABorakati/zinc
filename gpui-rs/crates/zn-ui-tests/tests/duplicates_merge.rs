//! Duplicate merge through `AppState` and the real merge pane: per-field choices,
//! "Not Duplicates", hand-picked "Merge Items…", and no data loss (the merged-away
//! items go to the Trash with their own tags, collections, notes and attachments).
//!
//! Every test opens an isolated throwaway SQLite library (`TempLibraryFixture`) and
//! never touches `data/library.sqlite`.

use gpui::{
    point, px, size, AppContext as _, Entity, IntoElement, Modifiers, TestAppContext,
    VisualTestContext,
};
use serde_json::{json, Value};
use zn_base::traits::{SqlBackend, SqlValue};
use zn_db::db::collections::{add_items_to_collection, create_collection, CreateCollectionOptions};
use zn_db::db::items::{add_related, create_item, get_item_detail, CreateItemOptions};
use zn_db::db::libraries::USER_LIBRARY;
use zn_db::db::tags::add_tags;
use zn_services::detect_duplicate_sets;
use zn_ui_chrome::DuplicatesMergePane;
use zn_ui_list::item_context_menu;
use zn_ui_state::{ActiveDialog, AppState, ExtraAction, MenuAction, PopupMenuItem, ToastKind};
use zn_ui_tests::{EnvIsolationGuard, TempLibraryFixture};

const KEPT: &str = "AAAA0001";
const OTHER: &str = "AAAA0002";
const THIRD: &str = "AAAA0003";

fn create(db: &dyn SqlBackend, key: &str, title: &str, doi: &str, added: &str) {
    let data = json!({ "itemType": "journalArticle", "title": title, "DOI": doi })
        .as_object()
        .cloned()
        .unwrap_or_default();
    create_item(
        db,
        &data,
        Some(USER_LIBRARY),
        CreateItemOptions {
            key: Some(key.to_owned()),
            now_iso: None,
        },
    )
    .expect("create item");
    db.execute(
        "UPDATE items
         SET date_added = ?, data = json_set(data, '$.dateAdded', ?)
         WHERE key = ?",
        &[
            SqlValue::Text(added.to_owned()),
            SqlValue::Text(added.to_owned()),
            SqlValue::Text(key.to_owned()),
        ],
    )
    .expect("set added date");
}

fn child(db: &dyn SqlBackend, parent: &str, item_type: &str, extra: Value) -> String {
    let mut data = json!({ "itemType": item_type, "parentItem": parent })
        .as_object()
        .cloned()
        .unwrap_or_default();
    if let Some(extra) = extra.as_object() {
        for (k, v) in extra {
            data.insert(k.clone(), v.clone());
        }
    }
    create_item(db, &data, Some(USER_LIBRARY), CreateItemOptions::default())
        .expect("create child")
        .data
        .get("key")
        .and_then(Value::as_str)
        .expect("child key")
        .to_owned()
}

fn collection(db: &dyn SqlBackend, key: &str, name: &str) {
    create_collection(
        db,
        name,
        None,
        Some(USER_LIBRARY),
        CreateCollectionOptions {
            key: Some(key.to_owned()),
        },
    )
    .expect("create collection");
}

fn deleted(db: &dyn SqlBackend, key: &str) -> i64 {
    let rows = db
        .query_rows(
            "SELECT deleted FROM items WHERE key = ?",
            &[SqlValue::Text(key.to_owned())],
        )
        .expect("read item");
    rows.first()
        .and_then(|r| r.get_i64("deleted"))
        .unwrap_or(-1)
}

fn rows_with(db: &dyn SqlBackend, sql: &str, key: &str) -> i64 {
    let rows = db
        .query_rows(sql, &[SqlValue::Text(key.to_owned())])
        .expect("count rows");
    rows.first().and_then(|r| r.get_i64("n")).unwrap_or(0)
}

fn tags(db: &dyn SqlBackend, key: &str) -> i64 {
    rows_with(
        db,
        "SELECT count(*) AS n FROM item_tags WHERE item_key = ?",
        key,
    )
}

fn collections(db: &dyn SqlBackend, key: &str) -> i64 {
    rows_with(
        db,
        "SELECT count(*) AS n FROM collection_items WHERE item_key = ?",
        key,
    )
}

fn notes(db: &dyn SqlBackend, key: &str) -> i64 {
    rows_with(
        db,
        "SELECT count(*) AS n FROM items WHERE parent_key = ? AND item_type = 'note'",
        key,
    )
}

fn attachments(db: &dyn SqlBackend, key: &str) -> i64 {
    rows_with(
        db,
        "SELECT count(*) AS n FROM items WHERE parent_key = ? AND item_type = 'attachment'",
        key,
    )
}

fn relations(detail: &zn_db::db::items::ItemDetail, predicate: &str) -> Vec<String> {
    let value = detail.data.get("relations").and_then(|r| r.get(predicate));
    match value {
        Some(Value::String(s)) => vec![s.clone()],
        Some(Value::Array(a)) => a
            .iter()
            .filter_map(|v| v.as_str().map(str::to_owned))
            .collect(),
        _ => Vec::new(),
    }
}

struct Rig<'a> {
    cx: &'a mut TestAppContext,
    state: Entity<AppState>,
    fixture: TempLibraryFixture,
    _env: EnvIsolationGuard,
}

fn open<'a>(
    cx: &'a mut TestAppContext,
    label: &str,
    seed: impl FnOnce(&dyn SqlBackend),
) -> Rig<'a> {
    let fixture = TempLibraryFixture::empty(label).expect("empty fixture");
    {
        let db = fixture.open_db().expect("open db");
        seed(&db as &dyn SqlBackend);
    }
    let env = EnvIsolationGuard::enter(Some(&fixture));
    let app_state = AppState::open(Some(fixture.db_path_str().unwrap().to_owned()), false)
        .expect("open library");
    cx.update(|cx| cx.set_global(app_state.build_theme_tokens()));
    let state = cx.update(|cx| cx.new(|_| app_state));
    Rig {
        cx,
        state,
        fixture,
        _env: env,
    }
}

fn seed_duplicate_pair(db: &dyn SqlBackend) {
    create(
        db,
        KEPT,
        "First title",
        "10.1000/same",
        "2020-01-01T00:00:00Z",
    );
    create(
        db,
        OTHER,
        "Second title",
        "10.1000/same",
        "2021-06-01T00:00:00Z",
    );
    create(
        db,
        THIRD,
        "Related third",
        "10.1000/third",
        "2019-01-01T00:00:00Z",
    );
    add_tags(db, KEPT, &["Kept".to_owned()]).expect("tag kept");
    add_tags(db, OTHER, &["Other".to_owned()]).expect("tag other");
    collection(db, "COL00001", "Alpha");
    collection(db, "COL00002", "Beta");
    add_items_to_collection(db, "COL00001", &[KEPT.to_owned()]).expect("kept collection");
    add_items_to_collection(db, "COL00002", &[OTHER.to_owned()]).expect("other collection");
    child(
        db,
        OTHER,
        "note",
        json!({ "note": "<div data-schema-version=\"9\"><p>Note</p></div>" }),
    );
    child(
        db,
        OTHER,
        "attachment",
        json!({
            "title": "Full Text PDF",
            "linkMode": "imported_file",
            "contentType": "application/pdf"
        }),
    );
    add_related(db, OTHER, &[THIRD.to_owned()]).expect("relate other to third");
}

#[gpui::test]
fn a_chosen_value_wins_and_tags_collections_children_and_relations_move_to_the_kept_item(
    cx: &mut TestAppContext,
) {
    let mut r = open(cx, "dup-merge-fields", seed_duplicate_pair);

    r.state.update(r.cx, |st, cx| {
        st.open_merge_items(vec![KEPT.to_owned(), OTHER.to_owned()], cx);
    });
    r.cx.read(|cx| {
        let st = r.state.read(cx);
        assert!(
            matches!(st.open_dialog, Some(ActiveDialog::DuplicateMerge)),
            "the merge pane opened"
        );
        let session = st.duplicate_merge.as_ref().expect("merge session");
        assert_eq!(
            session.master_key, KEPT,
            "the oldest version is kept by default"
        );
        assert!(session.fields.iter().any(|f| f.field == "title"));
        assert_eq!(session.choice_for("title"), Some(KEPT));
    });

    r.state.update(r.cx, |st, cx| {
        st.pick_duplicate_value("title", OTHER, cx);
    });
    r.state
        .update(r.cx, |st, cx| st.merge_duplicate_items_now(cx));
    r.cx.read(|cx| {
        let st = r.state.read(cx);
        assert_eq!(
            st.toasts.last().map(|t| t.title.as_str()),
            Some("Merged 2 duplicate items")
        );
        assert!(
            st.duplicate_merge.is_none(),
            "the pane clears after the merge"
        );
    });

    let db = r.fixture.open_db().expect("db");
    let master = get_item_detail(&db as &dyn SqlBackend, KEPT)
        .expect("detail")
        .expect("master exists");
    assert_eq!(
        master.data.get("title"),
        Some(&json!("Second title")),
        "the chosen version keeps its title"
    );
    assert_eq!(master.data.get("DOI"), Some(&json!("10.1000/same")));
    let master_tags: Vec<&str> = master.tags.iter().map(|t| t.tag.as_str()).collect();
    assert!(master_tags.contains(&"Kept") && master_tags.contains(&"Other"));
    let mut master_collections = master.collections.clone();
    master_collections.sort();
    assert_eq!(master_collections, ["COL00001", "COL00002"]);
    assert_eq!(
        master.children.len(),
        2,
        "the note and the attachment moved"
    );
    assert_eq!(deleted(&db, KEPT), 0, "the kept item stays in the library");
    assert_eq!(
        deleted(&db, OTHER),
        1,
        "the other version moved to the Trash"
    );
    assert_eq!(tags(&db, OTHER), 1, "its own tag row was not erased");
    assert_eq!(
        collections(&db, OTHER),
        1,
        "its own collection row was not erased"
    );
    assert_eq!(
        attachments(&db, OTHER),
        0,
        "the attachment was moved, not erased"
    );
    assert_eq!(attachments(&db, KEPT), 1);
    assert_eq!(notes(&db, KEPT), 1);
    let replaces = relations(&master, "dc:replaces");
    assert!(
        replaces
            .iter()
            .any(|u| u.ends_with(&format!("/items/{OTHER}"))),
        "the kept item records the merged-away version under dc:replaces, got {replaces:?}"
    );
    let related = relations(&master, "dc:relation");
    assert!(
        related
            .iter()
            .any(|u| u.ends_with(&format!("/items/{THIRD}"))),
        "the other version's relation moved to the kept item, got {related:?}"
    );
    assert!(
        detect_duplicate_sets(&db as &dyn SqlBackend, Some(USER_LIBRARY))
            .expect("detect")
            .is_empty(),
        "the merged set is gone from duplicate detection"
    );
}

#[gpui::test]
fn not_duplicates_hides_the_set_and_keeps_every_item(cx: &mut TestAppContext) {
    let mut r = open(cx, "dup-merge-not-duplicates", |db| {
        create(db, KEPT, "Same", "10.1000/same", "2020-01-01T00:00:00Z");
        create(db, OTHER, "Same", "10.1000/same", "2021-01-01T00:00:00Z");
    });
    {
        let db = r.fixture.open_db().expect("db");
        assert_eq!(
            detect_duplicate_sets(&db as &dyn SqlBackend, Some(USER_LIBRARY))
                .expect("detect")
                .len(),
            1
        );
    }
    r.state.update(r.cx, |st, cx| {
        st.open_merge_items(vec![KEPT.to_owned(), OTHER.to_owned()], cx);
        st.mark_duplicate_set_not_duplicates(cx);
    });
    r.cx.read(|cx| {
        let st = r.state.read(cx);
        assert_eq!(
            st.toasts.last().map(|t| (t.title.as_str(), t.kind)),
            Some(("Marked items as not duplicates", ToastKind::Success))
        );
        assert!(st.duplicate_merge.is_none());
    });
    let db = r.fixture.open_db().expect("db");
    assert!(
        detect_duplicate_sets(&db as &dyn SqlBackend, Some(USER_LIBRARY))
            .expect("detect")
            .is_empty()
    );
    assert_eq!(deleted(&db, KEPT), 0);
    assert_eq!(deleted(&db, OTHER), 0);
}

#[gpui::test]
fn the_pane_lists_both_versions_and_keeps_a_clicked_value(cx: &mut TestAppContext) {
    let mut r = open_pane(cx, "dup-merge-pane-clicks", seed_duplicate_pair);
    r.state.update(r.cx, |st, cx| {
        st.open_merge_items(vec![KEPT.to_owned(), OTHER.to_owned()], cx);
    });
    r.draw();

    let rows = r.cx.read(|cx| r.pane.read(cx).test_rendered_rows());
    assert!(
        rows.iter().any(|l| l == "Keep First title"),
        "the kept version is listed, got {rows:?}"
    );
    assert!(
        rows.iter().any(|l| l == "Keep Second title"),
        "the other version is listed, got {rows:?}"
    );
    assert!(rows.iter().any(|l| l == "Merge 2 items"));

    r.click("Title: Second title");
    r.cx.read(|cx| {
        let st = r.state.read(cx);
        let session = st.duplicate_merge.as_ref().expect("session");
        assert_eq!(
            session.choice_for("title"),
            Some(OTHER),
            "clicking a field value keeps that version's value"
        );
    });

    r.click("Merge 2 items");
    r.cx.read(|cx| {
        let st = r.state.read(cx);
        assert_eq!(
            st.toasts.last().map(|t| t.title.as_str()),
            Some("Merged 2 duplicate items")
        );
    });
    let db = r.fixture.open_db().expect("db");
    let master = get_item_detail(&db as &dyn SqlBackend, KEPT)
        .expect("detail")
        .expect("master");
    assert_eq!(master.data.get("title"), Some(&json!("Second title")));
    assert_eq!(deleted(&db, OTHER), 1);
}

#[gpui::test]
fn the_pane_merge_button_without_a_choice_keeps_the_master_values(cx: &mut TestAppContext) {
    let mut r = open_pane(cx, "dup-merge-pane-default", |db| {
        create(
            db,
            KEPT,
            "Kept title",
            "10.1000/same",
            "2020-01-01T00:00:00Z",
        );
        create(
            db,
            OTHER,
            "Other title",
            "10.1000/same",
            "2021-01-01T00:00:00Z",
        );
    });
    r.state.update(r.cx, |st, cx| {
        st.open_merge_items(vec![KEPT.to_owned(), OTHER.to_owned()], cx);
    });
    r.draw();
    r.click("Merge 2 items");
    let db = r.fixture.open_db().expect("db");
    let master = get_item_detail(&db as &dyn SqlBackend, KEPT)
        .expect("detail")
        .expect("master");
    assert_eq!(
        master.data.get("title"),
        Some(&json!("Kept title")),
        "with no explicit choice the master keeps its own value"
    );
    assert_eq!(deleted(&db, OTHER), 1);
}

#[gpui::test]
fn the_pane_not_duplicates_button_hides_the_set_and_keeps_both_items(cx: &mut TestAppContext) {
    let mut r = open_pane(cx, "dup-merge-pane-not-duplicates", |db| {
        create(db, KEPT, "Same", "10.1000/same", "2020-01-01T00:00:00Z");
        create(db, OTHER, "Same", "10.1000/same", "2021-01-01T00:00:00Z");
    });
    r.state.update(r.cx, |st, cx| {
        st.open_merge_items(vec![KEPT.to_owned(), OTHER.to_owned()], cx);
    });
    r.draw();
    r.click("Not Duplicates");
    r.cx.read(|cx| {
        assert_eq!(
            r.state.read(cx).toasts.last().map(|t| t.title.as_str()),
            Some("Marked items as not duplicates")
        );
    });
    let db = r.fixture.open_db().expect("db");
    assert!(
        detect_duplicate_sets(&db as &dyn SqlBackend, Some(USER_LIBRARY))
            .expect("detect")
            .is_empty()
    );
    assert_eq!(deleted(&db, KEPT), 0);
    assert_eq!(deleted(&db, OTHER), 0);
}

#[gpui::test]
fn merge_items_opens_the_pane_for_a_hand_picked_selection(cx: &mut TestAppContext) {
    let mut r = open(cx, "dup-merge-menu", |db| {
        create(db, KEPT, "First", "10.1000/one", "2020-01-01T00:00:00Z");
        create(db, OTHER, "Second", "10.1000/two", "2021-01-01T00:00:00Z");
    });
    r.state.update(r.cx, |st, _| {
        st.selected_keys = vec![KEPT.to_owned(), OTHER.to_owned()];
        st.primary_selected = Some(OTHER.to_owned());
    });
    let action = r.cx.read(|cx| {
        let st = r.state.read(cx);
        let item = st
            .items
            .iter()
            .find(|i| i.key == OTHER)
            .expect("item loaded");
        // "Merge Items…" is not in the default top level: it is inside "More".
        let menu = item_context_menu(st, item);
        assert!(
            !menu.iter().any(|entry| matches!(
                entry,
                PopupMenuItem::Action {
                    action: MenuAction::OpenMergeItems(_),
                    ..
                }
            )),
            "Merge Items… is not at the top level by default"
        );
        let more = menu
            .into_iter()
            .find_map(|entry| match entry {
                PopupMenuItem::Action {
                    action: MenuAction::Extra(ExtraAction::Enter(items)),
                    label,
                    ..
                } if label == "More ›" => Some(items),
                _ => None,
            })
            .expect("the More submenu");
        more.into_iter()
            .find_map(|entry| match entry {
                PopupMenuItem::Action {
                    action: action @ MenuAction::OpenMergeItems(_),
                    ..
                } => Some(action),
                _ => None,
            })
            .expect("Merge Items… entry for a multi-item selection")
    });
    r.state
        .update(r.cx, |st, cx| st.run_menu_action(action, cx));
    r.cx.read(|cx| {
        let st = r.state.read(cx);
        assert!(
            matches!(st.open_dialog, Some(ActiveDialog::DuplicateMerge)),
            "the merge pane opened from the item menu"
        );
        let session = st.duplicate_merge.as_ref().expect("merge session");
        assert_eq!(
            session.master_key, KEPT,
            "the oldest hand-picked item is kept"
        );
        assert_eq!(session.items.len(), 2);
        assert!(
            session.fields.iter().any(|f| f.field == "title"),
            "hand-picked items may differ in any field"
        );
    });
}

struct PaneRig<'a> {
    cx: &'a mut VisualTestContext,
    state: Entity<AppState>,
    pane: Entity<DuplicatesMergePane>,
    fixture: TempLibraryFixture,
    _env: EnvIsolationGuard,
}

fn open_pane<'a>(
    cx: &'a mut TestAppContext,
    label: &str,
    seed: impl FnOnce(&dyn SqlBackend),
) -> PaneRig<'a> {
    let fixture = TempLibraryFixture::empty(label).expect("empty fixture");
    {
        let db = fixture.open_db().expect("open db");
        seed(&db as &dyn SqlBackend);
    }
    let env = EnvIsolationGuard::enter(Some(&fixture));
    let app_state = AppState::open(Some(fixture.db_path_str().unwrap().to_owned()), false)
        .expect("open library");
    cx.update(|cx| cx.set_global(app_state.build_theme_tokens()));
    let state = cx.update(|cx| cx.new(|_| app_state));
    let st = state.clone();
    let (pane, vcx) = cx.add_window_view(move |_, cx| DuplicatesMergePane::new(st, cx));
    PaneRig {
        cx: vcx,
        state,
        pane,
        fixture,
        _env: env,
    }
}

impl PaneRig<'_> {
    fn draw(&mut self) {
        let pane = self.pane.clone();
        self.cx.draw(
            point(px(0.), px(0.)),
            size(px(900.), px(1400.)),
            move |_, _| pane.into_element(),
        );
        self.cx.run_until_parked();
    }

    fn click(&mut self, label: &str) {
        let bounds = self
            .cx
            .read(|cx| self.pane.read(cx).test_row_bounds(label))
            .unwrap_or_else(|| panic!("row {label:?} was not drawn"));
        self.cx
            .simulate_click(bounds.center(), Modifiers::default());
        self.cx.run_until_parked();
    }
}
