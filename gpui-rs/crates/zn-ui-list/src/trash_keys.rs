//! Delete in the item list, as Zotero (`gpui-ui/src/features/maintenance/ops.ts:115-149`):
//! in the Trash it deletes for good, inside a collection it takes the items out of that
//! collection (they stay in the library), anywhere else it moves them to the Trash.
//! An attachment or a note selected below an item is deleted instead of the item.
//! Shift+Delete always moves them to the Trash and skips the question.
//! Afterwards the next row is selected, so that Delete can be pressed again.

use std::collections::HashSet;

use gpui::Context;
use zn_ui_state::attachment_kind::in_order;
use zn_ui_state::{AppState, GroupBy, LibraryView};

use crate::ItemsPaneView;
use crate::rows::{Scope, shown_items};

impl ItemsPaneView {
    pub(crate) fn delete_selected(&mut self, shift: bool, cx: &mut Context<Self>) {
        let child = self.selected_child.borrow().clone();
        let scope = self.scope();
        let child = self.state.update(cx, |st, cx| {
            // Only items the list shows: a selection that a search, a filter or a collapsed group hid is
            // never trashed.
            let mut keys = st.delete_target_keys();
            if st.group_by != GroupBy::None || scope != Scope::All {
                let shown: HashSet<&str> =
                    shown_items(st, scope).into_iter().map(|i| st.items[i].key.as_str()).collect();
                keys.retain(|key| shown.contains(key.as_str()));
            }
            // The attachment or note selected below an item, not the item. After Select All, all the items.
            if let Some((parent_key, child_key)) = child
                && !st.ranked_results_shown()
                && st.selected_keys.len() <= 1
            {
                if !keys.contains(&parent_key) {
                    return None;
                }
                if st.view == LibraryView::Trash {
                    st.confirm_delete_permanently(&[child_key], cx);
                    return None;
                }
                if !shift && st.ask_before_trash {
                    st.confirm_move_row_to_trash(child_key, cx);
                    return None;
                }
                let next = row_after_removal(st, &parent_key, &child_key);
                st.set_items_deleted(std::slice::from_ref(&child_key), true, cx);
                let removed = st
                    .item_children
                    .get(&parent_key)
                    .is_none_or(|children| children.iter().all(|c| c.key != child_key));
                if removed && let Some((key, kind)) = &next {
                    let at = st.items.iter().position(|item| item.key == parent_key).unwrap_or_default();
                    crate::select_child_in_state(st, at, &parent_key, key, kind, false, cx);
                }
                return removed.then(|| next.map(|(key, _)| (parent_key, key)));
            }
            if keys.is_empty() {
                return None;
            }
            st.extra.next_after_removal = item_after_removal(st, scope, &keys).map(|next| (keys.clone(), next));
            // The Trash only ever deletes for good, and always asks first.
            if st.view == LibraryView::Trash {
                st.confirm_delete_permanently(&keys, cx);
                return None;
            }
            if let LibraryView::Collection(collection_key) = st.view.clone()
                && !shift
            {
                st.confirm_remove_items_from_collection(&collection_key, &keys, cx);
                return None;
            }
            if shift {
                st.set_items_deleted(&keys, true, cx);
            } else {
                st.confirm_move_to_trash(keys, cx);
            }
            None
        });
        if let Some(next) = child {
            *self.selected_child.borrow_mut() = next;
            cx.notify();
        }
    }
}

/// The key of the item to select once `removed` are gone: the one below the last of them, else the one above it.
fn item_after_removal(st: &AppState, scope: Scope, removed: &[String]) -> Option<String> {
    let shown: Vec<&str> = shown_items(st, scope).into_iter().map(|i| st.items[i].key.as_str()).collect();
    let removed: HashSet<&str> = removed.iter().map(String::as_str).collect();
    let last = shown.iter().rposition(|key| removed.contains(key))?;
    let next = shown.get(last + 1).or_else(|| shown[..last].iter().rev().find(|key| !removed.contains(*key)))?;
    Some((*next).to_owned())
}

/// The key and the type of the attachment or note to select once `child_key` is gone: the one below it, else the one
/// above it.
pub(crate) fn row_after_removal(st: &AppState, parent_key: &str, child_key: &str) -> Option<(String, String)> {
    let children = in_order(st.item_children.get(parent_key)?, st.child_order);
    let at = children.iter().position(|c| c.key == child_key)?;
    let next = children.get(at + 1).or_else(|| children.get(at.checked_sub(1)?))?;
    Some((next.key.clone(), next.item_type.clone()))
}

#[cfg(all(test, not(target_arch = "wasm32")))]
mod tests {
    use gpui::{AppContext as _, Focusable as _, TestAppContext};
    use zn_ui_state::{AppState, GroupBy, LibraryView, QuickSearchMode, ViewMode};

    use crate::{ItemsPaneView, set_primary_item_open};

    /// The demo library with one article that has two attachments and a note, and a way to press keys in its list.
    fn list_of_one_article(
        cx: &mut TestAppContext,
    ) -> (gpui::Entity<AppState>, gpui::Entity<ItemsPaneView>, &mut gpui::VisualTestContext) {
        let mut app = AppState::open(None, true).expect("demo state");
        for sql in [
            "DELETE FROM items",
            "INSERT INTO items(key, item_type, parent_key, title, data, date_added, date_modified, deleted, library_id)
             VALUES ('ARTICLE1', 'journalArticle', NULL, 'An article', '{}', '2026-01-01', '2026-01-01', 0, 1),
                    ('ATTACHM1', 'attachment', 'ARTICLE1', 'One', '{}', '2026-01-02', '2026-01-02', 0, 1),
                    ('ATTACHM2', 'attachment', 'ARTICLE1', 'Two', '{}', '2026-01-03', '2026-01-03', 0, 1),
                    ('NOTE0001', 'note', 'ARTICLE1', 'Three', '{\"title\":\"Three\"}', '2026-01-04', '2026-01-04', 0, 1)",
            "INSERT INTO collections(key, name, parent_key, library_id) VALUES('ANYCOLL1', 'Any', NULL, 1)",
            "INSERT INTO collection_items(collection_key, item_key) VALUES('ANYCOLL1', 'ARTICLE1')",
        ] {
            app.db().execute(sql, &[]).expect(sql);
        }
        app.reload_items_sync();
        app.group_by = GroupBy::None;
        app.view_mode = ViewMode::Table;
        app.ask_before_trash = false;
        cx.update(|cx| cx.set_global(app.build_theme_tokens()));
        let state = cx.update(|cx| cx.new(|_| app));
        state.update(cx, |st, cx| {
            st.select_item("ARTICLE1".into(), 0, false, false, cx);
            set_primary_item_open(st, true, cx);
        });
        let list_state = state.clone();
        let (list, vcx) = cx.add_window_view(move |_, cx| ItemsPaneView::new(list_state, cx));
        vcx.update(|window, cx| {
            let focus = list.read(cx).focus_handle(cx);
            window.focus(&focus, cx);
        });
        vcx.run_until_parked();
        (state, list, vcx)
    }

    fn listed(st: &AppState) -> Vec<&str> {
        st.items.iter().map(|i| i.key.as_str()).collect()
    }

    fn below_the_article(st: &AppState) -> Vec<&str> {
        st.item_children["ARTICLE1"].iter().map(|c| c.key.as_str()).collect()
    }

    #[gpui::test]
    fn delete_removes_the_selected_attachment_and_not_its_item(cx: &mut TestAppContext) {
        let (state, list, vcx) = list_of_one_article(cx);
        for view in [LibraryView::Collection("ANYCOLL1".into()), LibraryView::MyLibrary] {
            for (key, left, next) in [
                ("delete", vec!["ATTACHM2", "NOTE0001"], "ATTACHM2"),
                ("shift-delete", vec!["NOTE0001"], "NOTE0001"),
            ] {
                state.update(vcx, |st, _| st.view = view.clone());
                *vcx.read(|cx| list.read(cx).selected_child.clone()).borrow_mut() =
                    Some(("ARTICLE1".into(), if key == "delete" { "ATTACHM1" } else { "ATTACHM2" }.into()));
                vcx.simulate_keystrokes(key);
                vcx.read(|cx| {
                    let st = state.read(cx);
                    assert_eq!(listed(st), ["ARTICLE1"]);
                    assert_eq!(below_the_article(st), left);
                    assert!(st.open_dialog.is_none());
                    assert_eq!(list.read(cx).selected_child_key().as_deref(), Some(next));
                    // The next note opens in the item pane, as after a click on it.
                    assert_eq!(st.editing_note_key.as_deref(), (next == "NOTE0001").then_some(next));
                });
            }
            state.update(vcx, |st, cx| {
                st.set_items_deleted(&["ATTACHM1".into(), "ATTACHM2".into()], false, cx);
                assert_eq!(below_the_article(st), ["ATTACHM1", "ATTACHM2", "NOTE0001"]);
            });
        }
    }

    /// `ARTICLE1` and four more articles, in this order. The first one is selected.
    fn add_four_articles(state: &gpui::Entity<AppState>, vcx: &mut gpui::VisualTestContext) {
        state.update(vcx, |st, cx| {
            st.db()
                .execute("UPDATE items SET data = '{\"key\":\"ARTICLE1\"}' WHERE key = 'ARTICLE1'", &[])
                .expect("the first article");
            for n in 2..=5 {
                st.db()
                    .execute(
                        &format!(
                            "INSERT INTO items(key, item_type, title, data, date_added, date_modified, deleted, library_id)
                             VALUES ('ARTICLE{n}', 'journalArticle', 'Article {n}', '{{\"key\":\"ARTICLE{n}\"}}', '2026-01-0{n}', '2026-01-0{n}', 0, 1)"
                        ),
                        &[],
                    )
                    .expect("an article");
                st.db()
                    .execute(
                        &format!("INSERT INTO collection_items(collection_key, item_key) VALUES('ANYCOLL1', 'ARTICLE{n}')"),
                        &[],
                    )
                    .expect("in the collection");
            }
            st.sort_levels = vec![zn_ui_state::SortLevel { key: "dateAdded".into(), dir: zn_ui_state::SortDir::Asc }];
            st.reload_items_sync();
            assert_eq!(listed(st), ["ARTICLE1", "ARTICLE2", "ARTICLE3", "ARTICLE4", "ARTICLE5"]);
            set_primary_item_open(st, false, cx);
            cx.notify();
        });
        vcx.run_until_parked();
    }

    fn select(state: &gpui::Entity<AppState>, vcx: &mut gpui::VisualTestContext, keys: &[&str]) {
        state.update(vcx, |st, cx| {
            for (n, key) in keys.iter().enumerate() {
                let at = st.items.iter().position(|i| i.key == *key).expect("listed");
                st.select_item((*key).into(), at, false, n > 0, cx);
            }
        });
    }

    fn selected(state: &gpui::Entity<AppState>, vcx: &mut gpui::VisualTestContext) -> Vec<String> {
        vcx.read(|cx| {
            let st = state.read(cx);
            let shown = st.selected_detail.as_ref().and_then(|d| d.data["key"].as_str());
            assert_eq!(shown, st.primary_selected.as_deref(), "the item pane shows the selected item");
            st.selected_keys.clone()
        })
    }

    fn accept(state: &gpui::Entity<AppState>, vcx: &mut gpui::VisualTestContext) {
        state.update(vcx, |st, cx| {
            let Some(zn_ui_state::ActiveDialog::TrashConfirm(action)) = st.open_dialog.take() else {
                panic!("no question");
            };
            st.confirm_trash_action(&action, cx);
        });
        vcx.run_until_parked();
    }

    #[gpui::test]
    fn delete_can_be_pressed_again_for_the_next_item(cx: &mut TestAppContext) {
        let (state, _list, vcx) = list_of_one_article(cx);
        add_four_articles(&state, vcx);
        select(&state, vcx, &["ARTICLE3"]);
        vcx.simulate_keystrokes("delete");
        assert_eq!(selected(&state, vcx), ["ARTICLE4"]);
        vcx.simulate_keystrokes("shift-delete");
        assert_eq!(selected(&state, vcx), ["ARTICLE5"]);
        // Nothing below: the one above.
        vcx.simulate_keystrokes("delete");
        assert_eq!(selected(&state, vcx), ["ARTICLE2"]);
        vcx.simulate_keystrokes("delete delete");
        assert!(vcx.read(|cx| state.read(cx).items.is_empty()));
    }

    #[gpui::test]
    fn the_next_item_is_selected_after_the_question(cx: &mut TestAppContext) {
        let (state, _list, vcx) = list_of_one_article(cx);
        add_four_articles(&state, vcx);
        // Out of a collection.
        state.update(vcx, |st, _| {
            st.view = LibraryView::Collection("ANYCOLL1".into());
            st.reload_items_sync();
        });
        select(&state, vcx, &["ARTICLE1"]);
        vcx.simulate_keystrokes("delete");
        accept(&state, vcx);
        assert_eq!(selected(&state, vcx), ["ARTICLE2"]);
        // Several items, not next to each other.
        state.update(vcx, |st, _| {
            st.view = LibraryView::MyLibrary;
            st.reload_items_sync();
        });
        select(&state, vcx, &["ARTICLE1", "ARTICLE3"]);
        vcx.simulate_keystrokes("delete");
        accept(&state, vcx);
        assert_eq!(selected(&state, vcx), ["ARTICLE4"]);
        // For good, in the Trash.
        state.update(vcx, |st, _| {
            st.view = LibraryView::Trash;
            st.reload_items_sync();
            assert_eq!(listed(st), ["ARTICLE1", "ARTICLE3"]);
        });
        select(&state, vcx, &["ARTICLE1"]);
        vcx.simulate_keystrokes("delete");
        accept(&state, vcx);
        assert_eq!(selected(&state, vcx), ["ARTICLE3"]);
    }

    #[gpui::test]
    fn the_next_search_result_follows_the_order_of_the_results(cx: &mut TestAppContext) {
        let (state, _list, vcx) = list_of_one_article(cx);
        add_four_articles(&state, vcx);
        state.update(vcx, |st, _| {
            st.qmode = QuickSearchMode::Fulltext;
            st.filter_query = "article".into();
            st.group_by = GroupBy::Year;
            let place = |key: &str| ["ARTICLE4", "ARTICLE1", "ARTICLE3"].iter().position(|known| *known == key);
            st.items.retain(|item| place(&item.key).is_some());
            st.items.sort_by_key(|item| place(&item.key));
            let after = |removed: &str| super::item_after_removal(st, super::Scope::All, &[removed.to_owned()]);
            assert_eq!(after("ARTICLE4").as_deref(), Some("ARTICLE1"));
            assert_eq!(after("ARTICLE3").as_deref(), Some("ARTICLE1"));
            assert_eq!(after("ARTICLE2"), None);
        });
    }

    #[gpui::test]
    fn holding_delete_removes_one_item(cx: &mut TestAppContext) {
        let (state, _list, vcx) = list_of_one_article(cx);
        add_four_articles(&state, vcx);
        select(&state, vcx, &["ARTICLE2"]);
        for is_held in [false, true, true] {
            vcx.simulate_event(gpui::KeyDownEvent {
                keystroke: gpui::Keystroke::parse("delete").expect("a key"),
                is_held,
                prefer_character_input: false,
            });
        }
        assert_eq!(vcx.read(|cx| listed(state.read(cx)).len()), 4);
        assert_eq!(selected(&state, vcx), ["ARTICLE3"]);
    }

    #[gpui::test]
    fn delete_asks_before_a_single_row_goes_to_the_trash(cx: &mut TestAppContext) {
        let (state, list, vcx) = list_of_one_article(cx);
        let question = |vcx: &mut gpui::VisualTestContext| {
            vcx.read(|cx| match &state.read(cx).open_dialog {
                Some(zn_ui_state::ActiveDialog::TrashConfirm(action)) => Some(action.title()),
                _ => None,
            })
        };
        state.update(vcx, |st, _| st.ask_before_trash = true);
        *vcx.read(|cx| list.read(cx).selected_child.clone()).borrow_mut() = Some(("ARTICLE1".into(), "ATTACHM1".into()));
        vcx.simulate_keystrokes("delete");
        assert_eq!(question(vcx).as_deref(), Some("Move \"One\" to the Trash?"));
        assert_eq!(vcx.read(|cx| below_the_article(state.read(cx)).len()), 3, "nothing happens before the answer");
        vcx.run_until_parked();
        accept(&state, vcx);
        assert_eq!(vcx.read(|cx| below_the_article(state.read(cx)).join(" ")), "ATTACHM2 NOTE0001");
        assert_eq!(vcx.read(|cx| list.read(cx).selected_child_key()).as_deref(), Some("ATTACHM2"));
        // The next row goes the same way, and Shift+Delete does not ask.
        vcx.simulate_keystrokes("shift-delete");
        assert_eq!((question(vcx), vcx.read(|cx| below_the_article(state.read(cx)).len())), (None, 1));

        *vcx.read(|cx| list.read(cx).selected_child.clone()).borrow_mut() = None;
        vcx.simulate_keystrokes("delete");
        assert_eq!(question(vcx).as_deref(), Some("Move \"An article\" to the Trash?"));
        accept(&state, vcx);
        assert!(vcx.read(|cx| state.read(cx).items.is_empty()));
    }

    #[gpui::test]
    fn the_trash_lists_and_restores_a_single_attachment(cx: &mut TestAppContext) {
        let (state, _list, vcx) = list_of_one_article(cx);
        state.update(vcx, |st, cx| {
            st.set_items_deleted(&["ATTACHM1".into(), "NOTE0001".into()], true, cx);
            st.view = LibraryView::Trash;
            st.reload_items_sync();
            let mut keys = listed(st);
            keys.sort_unstable();
            assert_eq!(keys, ["ATTACHM1", "NOTE0001"]);
            assert_eq!(st.total_items, 2);

            st.set_items_deleted(&["ATTACHM1".into()], false, cx);
            assert_eq!(listed(st), ["NOTE0001"]);
            assert_eq!(st.total_items, 1);

            // The note has no row while its item is in the Trash too.
            st.set_items_deleted(&["ARTICLE1".into()], true, cx);
            st.reload_items_sync();
            assert_eq!(listed(st), ["ARTICLE1"]);
            st.set_items_deleted(&["ARTICLE1".into()], false, cx);
            st.reload_items_sync();
            assert_eq!(listed(st), ["NOTE0001"]);

            st.delete_permanently(&["NOTE0001".into()], cx);
            assert!(st.items.is_empty());
            st.view = LibraryView::MyLibrary;
            st.reload_items_sync();
            assert_eq!(listed(st), ["ARTICLE1"]);
        });
    }

    #[gpui::test]
    fn delete_after_select_all_asks_about_the_items(cx: &mut TestAppContext) {
        let (state, list, vcx) = list_of_one_article(cx);
        state.update(vcx, |st, cx| {
            st.db()
                .execute(
                    "INSERT INTO items(key, item_type, title, data, date_added, date_modified, deleted, library_id)
                     VALUES ('ARTICLE2', 'journalArticle', 'Another', '{}', '2026-01-05', '2026-01-05', 0, 1)",
                    &[],
                )
                .expect("another article");
            st.reload_items_sync();
            cx.notify();
        });
        *vcx.read(|cx| list.read(cx).selected_child.clone()).borrow_mut() =
            Some(("ARTICLE1".into(), "ATTACHM1".into()));
        state.update(vcx, |st, _| st.selected_keys = vec!["ARTICLE1".into(), "ARTICLE2".into()]);
        vcx.simulate_keystrokes("delete");
        vcx.read(|cx| {
            let st = state.read(cx);
            assert!(st.open_dialog.is_some());
            assert_eq!(below_the_article(st).len(), 3);
        });
    }

    #[gpui::test]
    fn the_item_follows_the_removal_of_its_main_file(cx: &mut TestAppContext) {
        let (state, _list, vcx) = list_of_one_article(cx);
        state.update(vcx, |st, cx| {
            st.db()
                .execute(
                    "INSERT INTO attachments(item_key, link_mode, content_type)
                     VALUES ('ATTACHM1', 'imported_file', 'application/pdf')",
                    &[],
                )
                .expect("the PDF");
            st.reload_items_sync();
            let main = |st: &AppState| st.items[0].primary_attachment.as_ref().map(|main| main.key.clone());
            assert_eq!(main(st).as_deref(), Some("ATTACHM1"));
            st.set_items_deleted(&["ATTACHM1".into()], true, cx);
            assert_eq!(main(st), None);
            st.set_items_deleted(&["ATTACHM1".into()], false, cx);
            assert_eq!(main(st).as_deref(), Some("ATTACHM1"));

            // Deleting it for good, below an item that is in the Trash.
            st.set_items_deleted(&["ARTICLE1".into()], true, cx);
            st.view = LibraryView::Trash;
            st.reload_items_sync();
            st.toggle_item_children("ARTICLE1", cx);
            assert_eq!(st.items[0].attachment_count, 2);
            st.delete_permanently(&["ATTACHM1".into()], cx);
            assert_eq!((st.items[0].attachment_count, main(st)), (1, None));
        });
    }

    #[gpui::test]
    fn a_search_in_the_trash_finds_a_single_attachment(cx: &mut TestAppContext) {
        let (state, _list, vcx) = list_of_one_article(cx);
        state.update(vcx, |st, cx| {
            st.view = LibraryView::Trash;
            // Also without a change of the view: a redo can remove it while the Trash is shown.
            st.set_items_deleted(&["NOTE0001".into(), "ATTACHM1".into()], true, cx);
            assert_eq!(listed(st).len(), 2);
            for mode in [QuickSearchMode::TitleCreatorYear, QuickSearchMode::Fields] {
                st.qmode = mode;
                for query in ["Th", "Three"] {
                    st.filter_query = query.into();
                    st.reload_items_sync();
                    assert_eq!(listed(st), ["NOTE0001"], "{query}");
                }
            }
        });
    }

    #[gpui::test]
    fn delete_leaves_the_items_of_a_collapsed_group_alone(cx: &mut TestAppContext) {
        let (state, _list, vcx) = list_of_one_article(cx);
        state.update(vcx, |st, cx| {
            st.group_by = GroupBy::ItemType;
            st.collapsed_groups.extend(crate::compute_groups(st).into_iter().map(|g| g.key));
            st.bump_items_revision();
            cx.notify();
        });
        vcx.simulate_keystrokes("delete");
        assert_eq!(vcx.read(|cx| listed(state.read(cx)).len()), 1);
        state.update(vcx, |st, cx| {
            st.collapsed_groups.clear();
            cx.notify();
        });
        vcx.simulate_keystrokes("delete");
        assert!(vcx.read(|cx| state.read(cx).items.is_empty()));
    }
}
