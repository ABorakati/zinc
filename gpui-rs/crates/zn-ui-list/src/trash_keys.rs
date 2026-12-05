//! Delete in the item list, as Zotero (`gpui-ui/src/features/maintenance/ops.ts:115-149`):
//! in the Trash it deletes for good, inside a collection it takes the items out of that
//! collection (they stay in the library), anywhere else it moves them to the Trash.
//! Shift+Delete always moves them to the Trash and skips the question.

use gpui::Context;
use zn_ui_state::LibraryView;

use crate::ItemsPaneView;

impl ItemsPaneView {
    pub(crate) fn delete_selected(&mut self, shift: bool, cx: &mut Context<Self>) {
        self.state.update(cx, |st, cx| {
            let keys: Vec<String> = if !st.selected_keys.is_empty() {
                st.selected_keys.clone()
            } else if let Some(pk) = st.primary_selected.clone() {
                vec![pk]
            } else {
                return;
            };
            // The Trash only ever deletes for good, and always asks first.
            if st.view == LibraryView::Trash {
                st.confirm_delete_permanently(&keys, cx);
                return;
            }
            if let LibraryView::Collection(collection_key) = st.view.clone()
                && !shift
            {
                st.confirm_remove_items_from_collection(&collection_key, &keys, cx);
                return;
            }
            if shift {
                st.set_items_deleted(&keys, true, cx);
            } else {
                st.confirm_move_to_trash(keys, cx);
            }
        });
    }
}
