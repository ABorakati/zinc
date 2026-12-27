//! Delete in the item list, as Zotero (`gpui-ui/src/features/maintenance/ops.ts:115-149`):
//! in the Trash it deletes for good, inside a collection it takes the items out of that
//! collection (they stay in the library), anywhere else it moves them to the Trash.
//! An attachment or a note selected below an item is deleted instead of the item.
//! Shift+Delete always moves them to the Trash and skips the question.

use std::collections::HashSet;

use gpui::Context;
use zn_ui_state::{AppState, GroupBy, LibraryView};

use crate::ItemsPaneView;

impl ItemsPaneView {
    pub(crate) fn delete_selected(&mut self, shift: bool, cx: &mut Context<Self>) {
        let child = self.selected_child.borrow().clone();
        let child = self.state.update(cx, |st, cx| {
            // Only items the list shows: a selection that a search, a filter or a collapsed group hid is
            // never trashed.
            let mut keys = st.delete_target_keys();
            let shows_items = !st.fulltext_results_shown() && !st.is_semantic_results_mode();
            if shows_items && st.group_by != GroupBy::None {
                let shown: HashSet<&str> =
                    crate::visible_item_indices(st).into_iter().map(|i| st.items[i].key.as_str()).collect();
                keys.retain(|key| shown.contains(key.as_str()));
            }
            // The attachment or note selected below an item, not the item.
            if let Some((parent_key, child_key)) = child
                && shows_items
            {
                if !keys.contains(&parent_key) {
                    return None;
                }
                let next = row_after_removal(st, &parent_key, &child_key);
                if st.view == LibraryView::Trash {
                    st.confirm_delete_permanently(&[child_key], cx);
                    return None;
                }
                st.set_items_deleted(std::slice::from_ref(&child_key), true, cx);
                let removed = st
                    .item_children
                    .get(&parent_key)
                    .is_none_or(|children| children.iter().all(|c| c.key != child_key));
                return removed.then(|| next.map(|next| (parent_key, next)));
            }
            if keys.is_empty() {
                return None;
            }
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

/// The attachment or note to select once `child_key` is gone: the one below it, else the one above it.
fn row_after_removal(st: &AppState, parent_key: &str, child_key: &str) -> Option<String> {
    let children = st.item_children.get(parent_key)?;
    let at = children.iter().position(|c| c.key == child_key)?;
    let next = children.get(at + 1).or_else(|| children.get(at.checked_sub(1)?))?;
    Some(next.key.clone())
}

#[cfg(all(test, not(target_arch = "wasm32")))]
mod tests {
    use gpui::{AppContext as _, Focusable as _, TestAppContext};
    use zn_ui_state::{AppState, GroupBy, LibraryView, ViewMode};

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
                    ('NOTE0001', 'note', 'ARTICLE1', 'Three', '{}', '2026-01-04', '2026-01-04', 0, 1)",
        ] {
            app.db().execute(sql, &[]).expect(sql);
        }
        app.reload_items_sync();
        app.group_by = GroupBy::None;
        app.view_mode = ViewMode::Table;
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
                });
            }
            state.update(vcx, |st, cx| {
                st.set_items_deleted(&["ATTACHM1".into(), "ATTACHM2".into()], false, cx);
                assert_eq!(below_the_article(st), ["ATTACHM1", "ATTACHM2", "NOTE0001"]);
            });
        }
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

            // With its item in the Trash too, the note is below the item and has no row of its own.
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
