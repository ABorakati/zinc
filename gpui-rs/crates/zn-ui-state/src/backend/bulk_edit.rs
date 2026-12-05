//! Bulk actions on the selected items: add or remove tags, change collections,
//! set or clear a field, and move to Trash.
//!
//! Each action applies one item at a time through the helpers the single-item paths use.
//! The database helpers open their own transactions, so one transaction cannot cover a
//! whole selection. Large selections ask for confirmation first (see `CONFIRM_OVER`).

use gpui::Context;
use serde_json::{Map, Value, json};
use zn_db::db::items::{get_item_detail, patch_item};
use zn_db::db::tags::remove_tags;

use super::AppState;
use crate::types::{ActiveDialog, BulkEdit, ToastKind};

/// Selections larger than this ask for confirmation before any change.
const CONFIRM_OVER: usize = 10;

/// Fields offered for a bulk set or clear, with the labels shown to the user.
const BULK_FIELDS: &[(&str, &str)] = &[
    ("publicationTitle", "Publication"),
    ("date", "Date"),
    ("publisher", "Publisher"),
    ("place", "Place"),
    ("volume", "Volume"),
    ("issue", "Issue"),
    ("pages", "Pages"),
    ("series", "Series"),
    ("language", "Language"),
    ("DOI", "DOI"),
    ("url", "URL"),
    ("rights", "Rights"),
    ("extra", "Extra"),
    ("archive", "Archive"),
    ("callNumber", "Call Number"),
    ("libraryCatalog", "Library Catalog"),
];

/// Plain-language label for a bulk field key. Keys not in the list show as typed.
pub fn bulk_field_label(field: &str) -> &str {
    BULK_FIELDS
        .iter()
        .find(|&&(k, _)| k == field)
        .map_or(field, |&(_, label)| label)
}

impl AppState {
    /// Runs `action` on `keys` now, or opens a confirmation dialog first.
    /// Tags, collections and fields confirm above `CONFIRM_OVER` items. Trash always confirms.
    /// Refused on a read-only library.
    pub fn request_bulk_edit(
        &mut self,
        keys: Vec<String>,
        action: BulkEdit,
        cx: &mut Context<Self>,
    ) {
        if keys.is_empty() || !self.guard_writable(cx) {
            return;
        }
        let n = keys.len();
        let (title, body, label) = match &action {
            BulkEdit::AddTag(tag) => (
                format!("Add tag \"{tag}\" to {n} items?"),
                "This will add the tag to every selected item.".to_owned(),
                "Add Tag",
            ),
            BulkEdit::RemoveTag(tag) => (
                format!("Remove tag \"{tag}\" from {n} items?"),
                "This will remove the tag from all selected items that have it.".to_owned(),
                "Remove Tag",
            ),
            BulkEdit::AddToCollection(_) => (
                format!("Add {n} items to this collection?"),
                "This will link all selected items to this collection.".to_owned(),
                "Add to Collection",
            ),
            BulkEdit::RemoveFromCollection(_) => (
                format!("Remove {n} items from this collection?"),
                "The items will remain in your library.".to_owned(),
                "Remove",
            ),
            BulkEdit::SetField { field, value } => {
                let field_label = bulk_field_label(field);
                if value.trim().is_empty() {
                    (
                        format!("Clear {field_label} on {n} items?"),
                        format!("This will clear \"{field_label}\" on every selected item that has this field."),
                        "Clear Field",
                    )
                } else {
                    (
                        format!("Set {field_label} on {n} items?"),
                        format!("This will update \"{field_label}\" on every selected item that has this field."),
                        "Set Field",
                    )
                }
            }
            BulkEdit::ClearField { field } => {
                let field_label = bulk_field_label(field);
                (
                    format!("Clear {field_label} on {n} items?"),
                    format!("This will clear \"{field_label}\" on every selected item that has this field."),
                    "Clear Field",
                )
            }
            BulkEdit::MoveToTrash => (
                format!("Move {n} items to Trash?"),
                "Items in Trash can be restored or deleted permanently.".to_owned(),
                "Move to Trash",
            ),
        };
        let confirm = matches!(action, BulkEdit::MoveToTrash) || n > CONFIRM_OVER;
        if !confirm {
            self.run_bulk_edit(&keys, action, cx);
            return;
        }
        self.open_dialog = Some(ActiveDialog::ConfirmBulkEdit {
            title,
            body,
            label: label.to_owned(),
            keys,
            action,
        });
        cx.notify();
    }

    /// Applies `action` to `keys`. The confirm dialog calls this with the keys it captured.
    pub fn run_bulk_edit(&mut self, keys: &[String], action: BulkEdit, cx: &mut Context<Self>) {
        match action {
            BulkEdit::AddTag(tag) => self.add_tag_to_items(keys, &tag, cx),
            BulkEdit::RemoveTag(tag) => self.remove_tag_from_items(keys, &tag, cx),
            BulkEdit::AddToCollection(col) => self.add_items_to_collection(keys, &col, cx),
            BulkEdit::RemoveFromCollection(col) => {
                self.remove_items_from_collection(&col, keys, cx)
            }
            BulkEdit::SetField { field, value } => {
                self.set_or_clear_field_on_items(keys, &field, &value, cx)
            }
            BulkEdit::ClearField { field } => self.set_or_clear_field_on_items(keys, &field, "", cx),
            BulkEdit::MoveToTrash => self.set_items_deleted(keys, true, cx),
        }
    }

    /// Removes `tag` from each key. Items without the tag are left as they are.
    pub fn remove_tag_from_items(&mut self, keys: &[String], tag: &str, cx: &mut Context<Self>) {
        if !self.guard_writable(cx) {
            return;
        }
        let mut count = 0usize;
        for k in keys {
            if remove_tags(&*self.db, k, &[tag.to_owned()]).is_ok() {
                count += 1;
            }
        }
        self.reindex_items(keys);
        self.services.acknowledge_db_self_write();
        self.reload_all_sync();
        self.load_selected_detail_sync();
        self.toast(
            format!("Removed tag \"{tag}\" from {count} item(s)"),
            None,
            ToastKind::Success,
            cx,
        );
    }

    /// Sets `field` to `value` on each key, or clears it when `value` is blank.
    /// Only items that already have the field key in their data are changed.
    pub fn set_or_clear_field_on_items(
        &mut self,
        keys: &[String],
        field: &str,
        value: &str,
        cx: &mut Context<Self>,
    ) {
        if !self.guard_writable(cx) {
            return;
        }
        let clearing = value.trim().is_empty();
        let stored = if clearing { "" } else { value };
        let mut count = 0usize;
        for k in keys {
            if let Ok(Some(det)) = get_item_detail(&*self.db, k)
                && det.data.contains_key(field)
            {
                let mut patch = Map::new();
                patch.insert(field.to_owned(), json!(stored));
                if patch_item(&*self.db, k, &patch).is_ok() {
                    count += 1;
                }
            }
        }
        self.reindex_items(keys);
        self.services.acknowledge_db_self_write();
        self.reload_all_sync();
        self.load_selected_detail_sync();
        let label = bulk_field_label(field);
        let message = if clearing {
            format!("Cleared \"{label}\" on {count} item(s)")
        } else {
            format!("Set \"{label}\" on {count} item(s)")
        };
        self.toast(message, None, ToastKind::Success, cx);
    }
}
