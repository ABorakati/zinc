//! Bulk actions on the selected items: add or remove tags, change collections,
//! set or clear a field, and move to Trash.
//!
//! Each action applies one item at a time through the helpers the single-item paths use.
//! The database helpers open their own transactions, so one transaction cannot cover a
//! whole selection. Large selections ask for confirmation first (see `CONFIRM_OVER`).

use std::collections::{HashMap, HashSet};

use gpui::Context;
use serde_json::{Map, Value, json};
use zn_base::traits::SqlValue;
use zn_db::db::items::{get_item_detail, patch_item};
use zn_db::db::tags::remove_tags;

use super::AppState;
use crate::types::{
    ActiveDialog, BulkEdit, BulkFieldEditMode, SharedFieldSummary, SharedFieldValue, ToastKind,
};
use crate::undo::{ItemFieldSnapshot, UndoAction};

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
        let mut removed_keys = Vec::new();
        for k in keys {
            let had_tag = get_item_detail(&*self.db, k)
                .ok()
                .flatten()
                .is_some_and(|det| det.tags.iter().any(|t| t.tag == tag));
            if had_tag && remove_tags(&*self.db, k, &[tag.to_owned()]).is_ok() {
                removed_keys.push(k.clone());
            }
        }
        let count = removed_keys.len();
        if !removed_keys.is_empty() {
            self.undo_stack.push(
                format!("Remove tag \"{tag}\" ({count} item(s))"),
                UndoAction::TagMembership {
                    tag: tag.to_owned(),
                    item_keys: removed_keys.clone(),
                    added: false,
                },
            );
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
        let mut changes = Vec::new();
        for k in keys {
            if let Ok(Some(det)) = get_item_detail(&*self.db, k)
                && det.data.contains_key(field)
            {
                let before = det.data.get(field).cloned();
                let after = Some(json!(stored));
                let mut patch = Map::new();
                patch.insert(field.to_owned(), json!(stored));
                if patch_item(&*self.db, k, &patch).is_ok() {
                    changes.push(ItemFieldSnapshot {
                        item_key: k.clone(),
                        field: field.to_owned(),
                        before,
                        after,
                    });
                }
            }
        }
        let count = changes.len();
        let label = bulk_field_label(field);
        if !changes.is_empty() {
            let undo_label = if clearing {
                format!("Batch Clear {label} ({count} items)")
            } else {
                format!("Batch Edit {label} ({count} items)")
            };
            self.undo_stack
                .push(undo_label, UndoAction::ItemFieldEdits { changes });
        }
        self.reindex_items(keys);
        self.services.acknowledge_db_self_write();
        self.reload_all_sync();
        self.load_selected_detail_sync();
        let message = if clearing {
            format!("Cleared \"{label}\" on {count} item(s)")
        } else {
            format!("Set \"{label}\" on {count} item(s)")
        };
        self.toast(message, None, ToastKind::Success, cx);
    }

    /// Inspects `fields` across `self.selected_keys` in a batched query (no N+1 per item),
    /// returning `Empty`, `Uniform(value)`, or `Mixed(distinct_count)` for each field.
    pub fn inspect_shared_fields(&self, fields: &[&str]) -> Vec<SharedFieldSummary> {
        let rows_by_key = self.fetch_items_data_map(&self.selected_keys);
        fields
            .iter()
            .map(|&field| {
                if self.selected_keys.is_empty() {
                    return SharedFieldSummary {
                        field: field.to_owned(),
                        state: SharedFieldValue::Empty,
                    };
                }
                let mut distinct: HashSet<String> = HashSet::new();
                let mut empty_count = 0usize;
                for key in &self.selected_keys {
                    let val = rows_by_key
                        .get(key.as_str())
                        .and_then(|d| d.get(field))
                        .map(value_as_field_text)
                        .unwrap_or_default();
                    let trimmed = val.trim();
                    if trimmed.is_empty() {
                        empty_count += 1;
                    } else {
                        distinct.insert(trimmed.to_owned());
                    }
                }
                let state = if distinct.is_empty() {
                    SharedFieldValue::Empty
                } else if distinct.len() == 1 && empty_count == 0 {
                    let only = distinct.into_iter().next().unwrap_or_default();
                    SharedFieldValue::Uniform(only)
                } else {
                    SharedFieldValue::Mixed(distinct.len() + usize::from(empty_count > 0))
                };
                SharedFieldSummary {
                    field: field.to_owned(),
                    state,
                }
            })
            .collect()
    }

    /// Applies `Set`, `Append` (comma/newline-aware), or `Clear` on `field` across all
    /// `self.selected_keys`, recording a single grouped undo entry.
    pub fn bulk_edit_field_across_selected(
        &mut self,
        field: &str,
        mode: BulkFieldEditMode,
        value: &str,
        cx: &mut Context<Self>,
    ) -> usize {
        if self.selected_keys.is_empty() || !self.guard_writable(cx) {
            return 0;
        }
        let keys = self.selected_keys.clone();
        let data_by_key = self.fetch_items_data_map(&keys);
        let mut changes = Vec::new();
        let mut touched_keys = Vec::new();

        for key in &keys {
            let Some(data) = data_by_key.get(key.as_str()) else {
                continue;
            };
            let before = data.get(field).cloned();
            let before_text = before.as_ref().map(value_as_field_text).unwrap_or_default();
            let next_text = match mode {
                BulkFieldEditMode::Set => value.to_owned(),
                BulkFieldEditMode::Append => append_field_value(field, &before_text, value),
                BulkFieldEditMode::Clear => String::new(),
            };
            if mode == BulkFieldEditMode::Clear && before_text.trim().is_empty() {
                continue;
            }
            if before.is_some() && before_text == next_text {
                continue;
            }
            if before.is_none() && next_text.is_empty() {
                continue;
            }
            let after = Some(Value::String(next_text.clone()));
            let mut patch = Map::new();
            patch.insert(field.to_owned(), Value::String(next_text));
            if patch_item(&*self.db, key, &patch).is_ok() {
                changes.push(ItemFieldSnapshot {
                    item_key: key.clone(),
                    field: field.to_owned(),
                    before,
                    after,
                });
                touched_keys.push(key.clone());
            }
        }

        let count = changes.len();
        let label = bulk_field_label(field);
        if count > 0 {
            let verb = match mode {
                BulkFieldEditMode::Set => "Batch Edit",
                BulkFieldEditMode::Append => "Batch Append",
                BulkFieldEditMode::Clear => "Batch Clear",
            };
            self.undo_stack.push(
                format!("{verb} {label} ({count} items)"),
                UndoAction::ItemFieldEdits { changes },
            );
            self.reindex_items(&touched_keys);
            self.services.acknowledge_db_self_write();
            self.reload_all_sync();
            self.load_selected_detail_sync();
        }
        let message = match mode {
            BulkFieldEditMode::Set => format!("Set \"{label}\" on {count} item(s)"),
            BulkFieldEditMode::Append => format!("Updated \"{label}\" on {count} item(s)"),
            BulkFieldEditMode::Clear => format!("Cleared \"{label}\" on {count} item(s)"),
        };
        self.toast(message, None, ToastKind::Success, cx);
        count
    }

    fn fetch_items_data_map(&self, keys: &[String]) -> HashMap<String, Map<String, Value>> {
        let mut out = HashMap::with_capacity(keys.len());
        for chunk in keys.chunks(500) {
            if chunk.is_empty() {
                continue;
            }
            let placeholders = vec!["?"; chunk.len()].join(", ");
            let sql = format!("SELECT key, data FROM items WHERE key IN ({placeholders})");
            let params: Vec<SqlValue> = chunk
                .iter()
                .map(|k| SqlValue::Text(k.clone()))
                .collect();
            if let Ok(rows) = self.db.query_rows(&sql, &params) {
                for row in rows {
                    let Some(k) = row.get_str("key") else {
                        continue;
                    };
                    let raw = row.get_str("data").unwrap_or("{}");
                    if let Ok(Value::Object(map)) = serde_json::from_str::<Value>(raw) {
                        out.insert(k.to_owned(), map);
                    }
                }
            }
        }
        out
    }
}

fn value_as_field_text(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        Value::Number(n) => n.to_string(),
        Value::Bool(b) => b.to_string(),
        Value::Null => String::new(),
        other => other.to_string(),
    }
}

fn append_field_value(field: &str, existing: &str, addition: &str) -> String {
    let add = addition.trim();
    if add.is_empty() {
        return existing.to_owned();
    }
    let cur = existing.trim_end();
    if cur.trim().is_empty() {
        return add.to_owned();
    }
    let use_newline = existing.contains('\n') || field == "extra";
    if use_newline {
        format!("{cur}\n{add}")
    } else if cur.ends_with(',') {
        format!("{cur} {add}")
    } else {
        format!("{cur}, {add}")
    }
}

#[cfg(all(test, not(target_arch = "wasm32")))]
mod tests {
    use super::*;
    use gpui::{AppContext as _, TestAppContext};
    use zn_db::db::items::{CreateItemOptions, create_item};
    use zn_db::db::libraries::USER_LIBRARY;

    #[test]
    fn append_field_value_handles_comma_and_newline_separators() {
        assert_eq!(append_field_value("publisher", "", "MIT Press"), "MIT Press");
        assert_eq!(
            append_field_value("publisher", "Nature", "Springer"),
            "Nature, Springer"
        );
        assert_eq!(
            append_field_value("publisher", "Nature,", "Springer"),
            "Nature, Springer"
        );
        assert_eq!(
            append_field_value("extra", "Line 1", "Line 2"),
            "Line 1\nLine 2"
        );
        assert_eq!(
            append_field_value("rights", "CC-BY\nNC", "SA"),
            "CC-BY\nNC\nSA"
        );
    }

    #[gpui::test]
    fn inspect_shared_fields_and_batch_edit_with_undo(cx: &mut TestAppContext) {
        let state = cx.update(|cx| cx.new(|_| AppState::open(None, true).expect("demo state")));
        state.update(cx, |st, cx| {
            let mut m1 = Map::new();
            m1.insert("itemType".into(), json!("journalArticle"));
            m1.insert("title".into(), json!("Alpha Paper"));
            m1.insert("publicationTitle".into(), json!("Nature"));
            m1.insert("language".into(), json!("en"));
            m1.insert("extra".into(), json!("Note A"));
            let k1 = create_item(&*st.db, &m1, Some(USER_LIBRARY), CreateItemOptions::default())
                .unwrap()
                .data
                .get("key")
                .and_then(Value::as_str)
                .unwrap()
                .to_owned();

            let mut m2 = Map::new();
            m2.insert("itemType".into(), json!("journalArticle"));
            m2.insert("title".into(), json!("Beta Paper"));
            m2.insert("publicationTitle".into(), json!("Science"));
            m2.insert("language".into(), json!("en"));
            let k2 = create_item(&*st.db, &m2, Some(USER_LIBRARY), CreateItemOptions::default())
                .unwrap()
                .data
                .get("key")
                .and_then(Value::as_str)
                .unwrap()
                .to_owned();

            st.selected_keys = vec![k1.clone(), k2.clone()];

            let summary = st.inspect_shared_fields(&["publicationTitle", "language", "archive"]);
            assert_eq!(
                summary,
                vec![
                    SharedFieldSummary {
                        field: "publicationTitle".into(),
                        state: SharedFieldValue::Mixed(2),
                    },
                    SharedFieldSummary {
                        field: "language".into(),
                        state: SharedFieldValue::Uniform("en".into()),
                    },
                    SharedFieldSummary {
                        field: "archive".into(),
                        state: SharedFieldValue::Empty,
                    },
                ]
            );

            // Set publication across both selected items as one grouped undo entry.
            let changed = st.bulk_edit_field_across_selected(
                "publicationTitle",
                BulkFieldEditMode::Set,
                "Lancet",
                cx,
            );
            assert_eq!(changed, 2);
            assert_eq!(
                st.undo_label(),
                Some("Batch Edit Publication (2 items)")
            );
            assert_eq!(
                get_item_detail(&*st.db, &k1)
                    .unwrap()
                    .unwrap()
                    .data
                    .get("publicationTitle")
                    .and_then(Value::as_str),
                Some("Lancet")
            );
            assert_eq!(
                get_item_detail(&*st.db, &k2)
                    .unwrap()
                    .unwrap()
                    .data
                    .get("publicationTitle")
                    .and_then(Value::as_str),
                Some("Lancet")
            );

            // Undo restores both items to their original distinct values.
            assert!(st.undo(cx));
            assert_eq!(
                get_item_detail(&*st.db, &k1)
                    .unwrap()
                    .unwrap()
                    .data
                    .get("publicationTitle")
                    .and_then(Value::as_str),
                Some("Nature")
            );
            assert_eq!(
                get_item_detail(&*st.db, &k2)
                    .unwrap()
                    .unwrap()
                    .data
                    .get("publicationTitle")
                    .and_then(Value::as_str),
                Some("Science")
            );

            // Append mode uses newline for `extra`.
            assert_eq!(
                st.bulk_edit_field_across_selected(
                    "extra",
                    BulkFieldEditMode::Append,
                    "Note B",
                    cx,
                ),
                2
            );
            assert_eq!(
                get_item_detail(&*st.db, &k1)
                    .unwrap()
                    .unwrap()
                    .data
                    .get("extra")
                    .and_then(Value::as_str),
                Some("Note A\nNote B")
            );
            assert_eq!(
                get_item_detail(&*st.db, &k2)
                    .unwrap()
                    .unwrap()
                    .data
                    .get("extra")
                    .and_then(Value::as_str),
                Some("Note B")
            );

            // Clear mode clears populated items.
            assert_eq!(
                st.bulk_edit_field_across_selected(
                    "language",
                    BulkFieldEditMode::Clear,
                    "",
                    cx,
                ),
                2
            );
            assert_eq!(
                get_item_detail(&*st.db, &k1)
                    .unwrap()
                    .unwrap()
                    .data
                    .get("language")
                    .and_then(Value::as_str),
                Some("")
            );
        });
    }
}
