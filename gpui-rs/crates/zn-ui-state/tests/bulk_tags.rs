#![cfg(not(target_arch = "wasm32"))]

use gpui::{AppContext as _, TestAppContext};
use serde_json::{Map, Value, json};
use zn_base::traits::{SqlBackend, SqlValue};
use zn_db::db::collections::{CreateCollectionOptions, add_items_to_collection, create_collection};
use zn_db::db::items::{CreateItemOptions, create_item, get_item_detail};
use zn_db::db::libraries::{GroupInfo, USER_LIBRARY, upsert_group_library};
use zn_db::db::tags::add_tags_at;
use zn_ui_state::{AppState, ToastKind};

fn make_article(db: &dyn SqlBackend, title: &str, lib: i64) -> String {
    let mut map = Map::new();
    map.insert("itemType".into(), json!("journalArticle"));
    map.insert("title".into(), json!(title));
    create_item(db, &map, Some(lib), CreateItemOptions::default())
        .unwrap()
        .data
        .get("key")
        .and_then(Value::as_str)
        .unwrap()
        .to_owned()
}

fn modified_of(db: &dyn SqlBackend, key: &str) -> String {
    db.query_rows(
        "SELECT date_modified FROM items WHERE key = ?",
        &[SqlValue::Text(key.to_owned())],
    )
    .unwrap()[0]
        .get_str("date_modified")
        .unwrap()
        .to_owned()
}

fn has_tag(db: &dyn SqlBackend, key: &str, tag: &str) -> bool {
    get_item_detail(db, key)
        .unwrap()
        .unwrap()
        .tags
        .iter()
        .any(|t| t.tag == tag)
}

#[gpui::test]
fn bulk_add_remove_tag_undo_redo_and_read_only_toast(cx: &mut TestAppContext) {
    let state = cx.update(|cx| cx.new(|_| AppState::open(None, true).expect("demo state")));
    state.update(cx, |st, cx| {
        let k1 = make_article(st.db(), "Needs Star", USER_LIBRARY);
        let k2 = make_article(st.db(), "Already Starred", USER_LIBRARY);
        let k3 = make_article(st.db(), "Also Needs Star", USER_LIBRARY);

        let old_ts = "2024-01-01T00:00:00Z";
        add_tags_at(st.db(), &k2, &["Starred".into()], Some(old_ts)).unwrap();
        assert_eq!(modified_of(st.db(), &k2), old_ts);

        let keys = vec![
            k1.clone(),
            "MISSING1".into(),
            k2.clone(),
            k1.clone(),
            k3.clone(),
        ];

        // Add Starred: only k1 and k3 change; k2 keeps old dateModified.
        st.add_tag_to_items(&keys, " Starred ", cx);
        assert!(has_tag(st.db(), &k1, "Starred"));
        assert!(has_tag(st.db(), &k2, "Starred"));
        assert!(has_tag(st.db(), &k3, "Starred"));
        assert_eq!(modified_of(st.db(), &k2), old_ts);
        assert_eq!(st.undo_label(), Some("Tag 2 item(s) with #Starred"));

        // Undo removes Starred only from k1 and k3; k2 stays starred and untouched.
        assert!(st.undo(cx));
        assert!(!has_tag(st.db(), &k1, "Starred"));
        assert!(has_tag(st.db(), &k2, "Starred"));
        assert!(!has_tag(st.db(), &k3, "Starred"));
        assert_eq!(modified_of(st.db(), &k2), old_ts);

        // Redo re-adds Starred to k1 and k3.
        assert!(st.redo(cx));
        assert!(has_tag(st.db(), &k1, "Starred"));
        assert!(has_tag(st.db(), &k2, "Starred"));
        assert!(has_tag(st.db(), &k3, "Starred"));

        // Remove Starred from mixed selection (k4 lacks it).
        let k4 = make_article(st.db(), "Never Starred", USER_LIBRARY);
        st.db()
            .execute(
                "UPDATE items SET date_modified = ?, data = json_set(data, '$.dateModified', ?) WHERE key = ?",
                &[
                    SqlValue::Text(old_ts.into()),
                    SqlValue::Text(old_ts.into()),
                    SqlValue::Text(k4.clone()),
                ],
            )
            .unwrap();
        st.remove_tag_from_items(&[k1.clone(), k4.clone(), "MISSING2".into()], "Starred", cx);
        assert!(!has_tag(st.db(), &k1, "Starred"));
        assert!(!has_tag(st.db(), &k4, "Starred"));
        assert_eq!(modified_of(st.db(), &k4), old_ts);
        assert_eq!(st.undo_label(), Some("Remove tag \"Starred\" (1 item(s))"));

        // Undo restores Starred only on k1, not k4.
        assert!(st.undo(cx));
        assert!(has_tag(st.db(), &k1, "Starred"));
        assert!(!has_tag(st.db(), &k4, "Starred"));
        assert_eq!(modified_of(st.db(), &k4), old_ts);

        // Read-only group item in selection while in My Library triggers error toast, not "Tagged 0 item(s)".
        let ro = upsert_group_library(
            st.db(),
            &GroupInfo {
                group_id: 901,
                name: "Locked Group".into(),
                editable: true,
                files_editable: true,
                version: 1,
            },
        )
        .unwrap();
        let ro_item = make_article(st.db(), "Locked Paper", ro.id);
        st.db()
            .execute(
                "UPDATE libraries SET editable = 0, files_editable = 0 WHERE id = ?",
                &[SqlValue::Integer(ro.id)],
            )
            .unwrap();
        let prev_undo = st.undo_label().map(str::to_owned);
        st.add_tag_to_items(&[k4.clone(), ro_item.clone()], "Denied", cx);
        assert!(!has_tag(st.db(), &k4, "Denied"));
        assert!(!has_tag(st.db(), &ro_item, "Denied"));
        assert_eq!(st.undo_label(), prev_undo.as_deref());
        let last = st.visible_toasts().last().expect("error toast");
        assert_eq!(last.kind, ToastKind::Error);
        assert_eq!(last.title, "Could not add the tag to the selected items");

        st.remove_tag_from_items(&[k1.clone(), ro_item.clone()], "Starred", cx);
        assert!(has_tag(st.db(), &k1, "Starred"));
        let last = st.visible_toasts().last().expect("error toast");
        assert_eq!(last.kind, ToastKind::Error);
        assert_eq!(last.title, "Could not remove the tag from the selected items");
    });
}

#[gpui::test]
fn bulk_add_items_to_collection_undo_limits_to_really_added_keys(cx: &mut TestAppContext) {
    let state = cx.update(|cx| cx.new(|_| AppState::open(None, true).expect("demo state")));
    state.update(cx, |st, cx| {
        let col = create_collection(
            st.db(),
            "Reading",
            None,
            Some(USER_LIBRARY),
            CreateCollectionOptions::default(),
        )
        .unwrap();
        let k1 = make_article(st.db(), "Already In Col", USER_LIBRARY);
        let k2 = make_article(st.db(), "Not Yet In Col", USER_LIBRARY);
        add_items_to_collection(st.db(), &col.key, std::slice::from_ref(&k1)).unwrap();
        let old_ts = "2024-01-01T00:00:00Z";
        st.db()
            .execute(
                "UPDATE items SET date_modified = ?, data = json_set(data, '$.dateModified', ?) WHERE key = ?",
                &[
                    SqlValue::Text(old_ts.into()),
                    SqlValue::Text(old_ts.into()),
                    SqlValue::Text(k1.clone()),
                ],
            )
            .unwrap();

        st.add_items_to_collection(
            &[k1.clone(), "MISSING1".into(), k2.clone(), k2.clone()],
            &col.key,
            cx,
        );
        assert_eq!(modified_of(st.db(), &k1), old_ts);
        assert!(
            get_item_detail(st.db(), &k1)
                .unwrap()
                .unwrap()
                .collections
                .contains(&col.key)
        );
        assert!(
            get_item_detail(st.db(), &k2)
                .unwrap()
                .unwrap()
                .collections
                .contains(&col.key)
        );
        assert_eq!(st.undo_label(), Some("Add 1 item(s) to collection"));

        // Undo removes only k2; k1 stays in the collection untouched.
        assert!(st.undo(cx));
        assert!(
            get_item_detail(st.db(), &k1)
                .unwrap()
                .unwrap()
                .collections
                .contains(&col.key)
        );
        assert!(
            !get_item_detail(st.db(), &k2)
                .unwrap()
                .unwrap()
                .collections
                .contains(&col.key)
        );
        assert_eq!(modified_of(st.db(), &k1), old_ts);
    });
}
