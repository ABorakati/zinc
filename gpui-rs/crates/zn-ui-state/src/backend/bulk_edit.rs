//! Bulk actions on the selected items: add or remove tags, change collections,
//! set or clear a field, and move to Trash.
//!
//! Tag and field changes to a selection are one transaction each: all of it or nothing.
//! Large selections ask for confirmation first (see `CONFIRM_OVER`).

use std::collections::{HashMap, HashSet};

use gpui::Context;
use serde_json::{Map, Value, json};
use zn_base::traits::SqlValue;
use zn_db::db::items::patch_item_in_tx;
use zn_db::db::keys::{in_tx, resolve_now_iso};
use zn_db::db::tags::remove_tag_from_items as db_remove_tag_from_items;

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
        let n_i64 = n as i64;
        let (title, body, label) = match &action {
            BulkEdit::AddTag(tag) => (
                zn_i18n::tf(
                    zn_i18n::MsgId::BulkConfirmAddTagTitle,
                    &[
                        ("tag", zn_i18n::Arg::Text(tag)),
                        ("count", zn_i18n::Arg::Int(n_i64)),
                    ],
                ),
                zn_i18n::t(zn_i18n::MsgId::BulkConfirmAddTagBody).to_string(),
                zn_i18n::t(zn_i18n::MsgId::BulkConfirmAddTagBtn).to_string(),
            ),
            BulkEdit::RemoveTag(tag) => (
                zn_i18n::tf(
                    zn_i18n::MsgId::BulkConfirmRemoveTagTitle,
                    &[
                        ("tag", zn_i18n::Arg::Text(tag)),
                        ("count", zn_i18n::Arg::Int(n_i64)),
                    ],
                ),
                zn_i18n::t(zn_i18n::MsgId::BulkConfirmRemoveTagBody).to_string(),
                zn_i18n::t(zn_i18n::MsgId::BulkConfirmRemoveTagBtn).to_string(),
            ),
            BulkEdit::AddToCollection(_) => (
                zn_i18n::tf(
                    zn_i18n::MsgId::BulkConfirmAddColTitle,
                    &[("count", zn_i18n::Arg::Int(n_i64))],
                ),
                zn_i18n::t(zn_i18n::MsgId::BulkConfirmAddColBody).to_string(),
                zn_i18n::t(zn_i18n::MsgId::BulkConfirmAddColBtn).to_string(),
            ),
            BulkEdit::RemoveFromCollection(_) => (
                zn_i18n::tf(
                    zn_i18n::MsgId::BulkConfirmRemoveColTitle,
                    &[("count", zn_i18n::Arg::Int(n_i64))],
                ),
                zn_i18n::t(zn_i18n::MsgId::BulkConfirmRemoveColBody).to_string(),
                zn_i18n::t(zn_i18n::MsgId::SecurityRemove).to_string(),
            ),
            BulkEdit::SetField { field, value } => {
                let field_label = bulk_field_label(field);
                if value.trim().is_empty() {
                    (
                        zn_i18n::tf(
                            zn_i18n::MsgId::BulkConfirmClearFieldTitle,
                            &[
                                ("field", zn_i18n::Arg::Text(field_label)),
                                ("count", zn_i18n::Arg::Int(n_i64)),
                            ],
                        ),
                        zn_i18n::tf(
                            zn_i18n::MsgId::BulkConfirmClearFieldBody,
                            &[("field", zn_i18n::Arg::Text(field_label))],
                        ),
                        zn_i18n::t(zn_i18n::MsgId::BulkConfirmClearFieldBtn).to_string(),
                    )
                } else {
                    (
                        zn_i18n::tf(
                            zn_i18n::MsgId::BulkConfirmSetFieldTitle,
                            &[
                                ("field", zn_i18n::Arg::Text(field_label)),
                                ("count", zn_i18n::Arg::Int(n_i64)),
                            ],
                        ),
                        zn_i18n::tf(
                            zn_i18n::MsgId::BulkConfirmSetFieldBody,
                            &[("field", zn_i18n::Arg::Text(field_label))],
                        ),
                        zn_i18n::t(zn_i18n::MsgId::BulkConfirmSetFieldBtn).to_string(),
                    )
                }
            }
            BulkEdit::ClearField { field } => {
                let field_label = bulk_field_label(field);
                (
                    zn_i18n::tf(
                        zn_i18n::MsgId::BulkConfirmClearFieldTitle,
                        &[
                            ("field", zn_i18n::Arg::Text(field_label)),
                            ("count", zn_i18n::Arg::Int(n_i64)),
                        ],
                    ),
                    zn_i18n::tf(
                        zn_i18n::MsgId::BulkConfirmClearFieldBody,
                        &[("field", zn_i18n::Arg::Text(field_label))],
                    ),
                    zn_i18n::t(zn_i18n::MsgId::BulkConfirmClearFieldBtn).to_string(),
                )
            }
            BulkEdit::MoveToTrash => (
                zn_i18n::tf(
                    zn_i18n::MsgId::BulkConfirmMoveTrashTitle,
                    &[("count", zn_i18n::Arg::Int(n_i64))],
                ),
                zn_i18n::t(zn_i18n::MsgId::BulkConfirmMoveTrashBody).to_string(),
                zn_i18n::t(zn_i18n::MsgId::ItemMenuMoveToTrash).to_string(),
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
            label,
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

    /// Removes `tag` from each key, and says so. Items without the tag are left as they are.
    pub fn remove_tag_from_items(&mut self, keys: &[String], tag: &str, cx: &mut Context<Self>) {
        let Some(count) = self.take_tag_from_items(keys, tag, cx) else {
            return;
        };
        self.toast(
            zn_i18n::tf(zn_i18n::MsgId::ToastRemovedTagFromItems, &[("tag", zn_i18n::Arg::Text(tag)), ("count", zn_i18n::Arg::Int(count as i64))]),
            None,
            ToastKind::Success,
            cx,
        );
    }

    /// Removes `tag` from each key. Returns how many items had it, or `None` if nothing could be changed.
    pub(super) fn take_tag_from_items(&mut self, keys: &[String], tag: &str, cx: &mut Context<Self>) -> Option<usize> {
        if !self.guard_writable(cx) {
            return None;
        }
        let removed_keys = match db_remove_tag_from_items(&*self.db, keys, tag) {
            Ok(removed) => removed,
            Err(err) => {
                self.toast(
                    zn_i18n::t(zn_i18n::MsgId::ToastRemoveTagSelectedErr).to_string(),
                    Some(err.to_string()),
                    ToastKind::Error,
                    cx,
                );
                return None;
            }
        };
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
            self.reindex_items(&removed_keys);
            self.services.acknowledge_db_self_write();
            self.items_changed(&removed_keys);
            self.reload_changed(cx);
        }
        Some(count)
    }

    /// Sets `field` to `value` on each key, or clears it when `value` is blank.
    /// Only items that already have the field key in their data are changed.
    /// Applies all changes in one transaction; on error nothing is changed.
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
        let label = bulk_field_label(field);
        let data_by_key = self.fetch_items_data_map(keys);
        let now = resolve_now_iso(&*self.db, None);
        let mut patch = Map::new();
        patch.insert(field.to_owned(), json!(stored));
        let mut changes = Vec::new();
        let result = in_tx(&*self.db, || {
            for k in keys {
                if let Some(data) = data_by_key.get(k.as_str())
                    && data.contains_key(field)
                {
                    let before = data.get(field).cloned();
                    let after = Some(json!(stored));
                    patch_item_in_tx(&*self.db, k, &patch, Some(&now))?;
                    changes.push(ItemFieldSnapshot {
                        item_key: k.clone(),
                        field: field.to_owned(),
                        before,
                        after,
                    });
                }
            }
            Ok(())
        });
        if result.is_err() {
            self.toast(
                zn_i18n::tf(zn_i18n::MsgId::ToastCouldNotUpdateField, &[("label", zn_i18n::Arg::Text(&label))]),
                Some(zn_i18n::t(zn_i18n::MsgId::ToastNothingChangedEditable).to_string().to_owned()),
                ToastKind::Error,
                cx,
            );
            return;
        }
        let count = changes.len();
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
        self.items_changed(keys);
        self.reload_changed(cx);
        let message = if clearing {
            format!("Cleared \"{label}\" on {count} item(s)")
        } else {
            format!("Set \"{label}\" on {count} item(s)")
        };
        self.toast(message, None, ToastKind::Success, cx);
    }

    /// Inspects `fields` across `self.selected_keys` using SQLite `json_each` + `GROUP BY` so
    /// each row's JSON is parsed once in SQLite and only distinct `(field, type, value)` tuples
    /// cross the database boundary.
    /// Returns `Empty`, `Uniform(value)`, or `Mixed(distinct_count)` for each field.
    pub fn inspect_shared_fields(&self, fields: &[&str]) -> Vec<SharedFieldSummary> {
        if fields.is_empty() {
            return Vec::new();
        }
        if self.selected_keys.is_empty() {
            return fields
                .iter()
                .map(|&field| SharedFieldSummary {
                    field: field.to_owned(),
                    state: SharedFieldValue::Empty,
                })
                .collect();
        }

        // Deduplicate keys so empty-row counting stays exact and duplicates aren't queried twice.
        let mut seen_keys: HashSet<&str> = HashSet::with_capacity(self.selected_keys.len());
        let query_keys: Vec<&str> = self
            .selected_keys
            .iter()
            .map(String::as_str)
            .filter(|k| seen_keys.insert(*k))
            .collect();
        let total_unique = query_keys.len();

        let field_index: HashMap<&str, usize> = fields
            .iter()
            .enumerate()
            .map(|(i, &f)| (f, i))
            .collect();
        let field_placeholders = vec!["?"; fields.len()].join(", ");
        // Keep bound parameters (`fields.len() + chunk.len()`) under SQLite's 999 limit.
        let chunk_size = 900usize.saturating_sub(fields.len()).clamp(1, 500);

        let mut distinct: Vec<HashSet<String>> =
            (0..fields.len()).map(|_| HashSet::new()).collect();
        let mut non_empty_counts: Vec<usize> = vec![0; fields.len()];

        for chunk in query_keys.chunks(chunk_size) {
            let key_placeholders = vec!["?"; chunk.len()].join(", ");
            // Guard with json_valid/json_type once per row so a malformed row never fails the query.
            let sql = format!(
                "SELECT je.key, je.type, je.value, COUNT(*) AS cnt \
                 FROM items \
                 CROSS JOIN json_each(CASE WHEN json_valid(items.data) AND json_type(items.data) = 'object' THEN items.data ELSE '{{}}' END) AS je \
                 WHERE items.key IN ({key_placeholders}) \
                   AND je.key IN ({field_placeholders}) \
                 GROUP BY je.key, je.type, je.value"
            );
            let mut params: Vec<SqlValue> = Vec::with_capacity(chunk.len() + fields.len());
            for &k in chunk {
                params.push(SqlValue::Text(k.to_owned()));
            }
            for &f in fields {
                params.push(SqlValue::Text(f.to_owned()));
            }
            if let Ok(rows) = self.db.query_rows(&sql, &params) {
                for row in rows {
                    let Some(field_name) = row.at(0).and_then(SqlValue::as_str) else {
                        continue;
                    };
                    let Some(&idx) = field_index.get(field_name) else {
                        continue;
                    };
                    let ty = row.at(1).and_then(SqlValue::as_str);
                    let val = row.at(2);
                    let cnt = row.at(3).and_then(SqlValue::as_i64).unwrap_or(0).max(0) as usize;
                    if let Some(trimmed) = sql_json_as_field_text(ty, val) {
                        distinct[idx].insert(trimmed);
                        non_empty_counts[idx] += cnt;
                    }
                }
            }
        }

        fields
            .iter()
            .zip(distinct.into_iter().zip(non_empty_counts))
            .map(|(&field, (set, non_empty))| {
                let empty_count = total_unique.saturating_sub(non_empty);
                let state = if set.is_empty() {
                    SharedFieldValue::Empty
                } else if set.len() == 1 && empty_count == 0 {
                    let only = set.into_iter().next().unwrap_or_default();
                    SharedFieldValue::Uniform(only)
                } else {
                    SharedFieldValue::Mixed(set.len() + usize::from(empty_count > 0))
                };
                SharedFieldSummary {
                    field: field.to_owned(),
                    state,
                }
            })
            .collect()
    }

    /// Applies `Set`, `Append` (comma/newline-aware), or `Clear` on `field` across all
    /// `self.selected_keys` in one transaction, recording a single grouped undo entry.
    /// On error nothing is changed.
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
        let label = bulk_field_label(field);
        let keys = self.selected_keys.clone();
        let data_by_key = self.fetch_items_data_map(&keys);
        let now = resolve_now_iso(&*self.db, None);
        let mut changes = Vec::new();
        let mut touched_keys = Vec::new();

        let result = in_tx(&*self.db, || {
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
                patch_item_in_tx(&*self.db, key, &patch, Some(&now))?;
                changes.push(ItemFieldSnapshot {
                    item_key: key.clone(),
                    field: field.to_owned(),
                    before,
                    after,
                });
                touched_keys.push(key.clone());
            }
            Ok(())
        });

        if result.is_err() {
            self.toast(
                zn_i18n::tf(zn_i18n::MsgId::ToastCouldNotUpdateField, &[("label", zn_i18n::Arg::Text(&label))]),
                Some(zn_i18n::t(zn_i18n::MsgId::ToastNothingChangedEditable).to_string().to_owned()),
                ToastKind::Error,
                cx,
            );
            return 0;
        }

        let count = changes.len();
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
            self.items_changed(&touched_keys);
            self.reload_changed(cx);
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

fn format_json_f64(f: f64) -> String {
    serde_json::Number::from_f64(f).map_or_else(|| f.to_string(), |n| n.to_string())
}

fn sql_json_as_field_text(ty: Option<&str>, val: Option<&SqlValue>) -> Option<String> {
    match (ty?, val) {
        ("null", _) => None,
        ("true", _) => Some("true".to_owned()),
        ("false", _) => Some("false".to_owned()),
        ("text" | "array" | "object", Some(SqlValue::Text(s))) => {
            let trimmed = s.trim();
            (!trimmed.is_empty()).then(|| trimmed.to_owned())
        }
        ("integer", Some(SqlValue::Integer(i))) => Some(i.to_string()),
        ("integer" | "real", Some(SqlValue::Real(f))) => Some(format_json_f64(*f)),
        ("real", Some(SqlValue::Integer(i))) => Some(i.to_string()),
        _ => None,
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
    use zn_db::db::items::get_item_detail;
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

    /// Reference implementation of the previous full-JSON `inspect_shared_fields` logic.
    fn legacy_inspect_shared_fields(
        st: &AppState,
        fields: &[&str],
    ) -> Vec<SharedFieldSummary> {
        let rows_by_key = st.fetch_items_data_map(&st.selected_keys);
        fields
            .iter()
            .map(|&field| {
                if st.selected_keys.is_empty() {
                    return SharedFieldSummary {
                        field: field.to_owned(),
                        state: SharedFieldValue::Empty,
                    };
                }
                let mut distinct: HashSet<String> = HashSet::new();
                let mut empty_count = 0usize;
                for key in &st.selected_keys {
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
                    SharedFieldValue::Uniform(distinct.into_iter().next().unwrap_or_default())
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

    #[gpui::test]
    fn inspect_shared_fields_matches_legacy_on_mixed_types_and_many_keys(cx: &mut TestAppContext) {
        let state = cx.update(|cx| cx.new(|_| AppState::open(None, false).expect("empty db")));
        state.update(cx, |st, _| {
            let insert_raw = |key: &str, data_json: &str| {
                st.db
                    .execute(
                        "INSERT INTO items(key, library_id, item_type, title, creators_summary, year, publication, date_added, date_modified, deleted, data) VALUES(?, ?, 'journalArticle', 'T', '', NULL, NULL, '2024-01-01T00:00:00Z', '2024-01-01T00:00:00Z', 0, ?)",
                        &[
                            SqlValue::Text(key.to_owned()),
                            SqlValue::Integer(USER_LIBRARY),
                            SqlValue::Text(data_json.to_owned()),
                        ],
                    )
                    .unwrap();
            };

            insert_raw(
                "EDGE0001",
                r#"{"itemType":"journalArticle","fText":"  Nature  ","fUniform":"  Same \t","fBool":true,"fBoolMix":true,"fNum":42,"fReal":1.0,"fNull":null,"fWs":" \t\n\u00a0 ","fArr":[1,2],"fObj":{"a":1,"b":2}}"#,
            );
            insert_raw(
                "EDGE0002",
                r#"{"itemType":"journalArticle","fText":"Nature","fUniform":"Same","fBool":true,"fBoolMix":false,"fNum":42.5,"fReal":1.0,"fNull":"","fWs":"","fArr":[1,2],"fObj":{"a":1,"b":2}}"#,
            );
            insert_raw(
                "EDGE0003",
                r#"{"itemType":"journalArticle","fText":"Science","fUniform":"Same","fBool":true,"fBoolMix":"other","fNull":null,"fWs":"   ","fArr":[1,2],"fObj":{"a":1,"b":2}}"#,
            );
            // Malformed JSON row must be treated as empty without failing the query.
            insert_raw("EDGE0004", "{not json");

            // Include a duplicate key and a key absent from `items`.
            st.selected_keys = vec![
                "EDGE0001".into(),
                "EDGE0002".into(),
                "EDGE0003".into(),
                "EDGE0001".into(),
                "MISSING1".into(),
            ];
            let fields = [
                "fText", "fUniform", "fBool", "fBoolMix", "fNum", "fReal", "fNull", "fWs",
                "fMissing", "fArr", "fObj",
            ];
            assert_eq!(
                st.inspect_shared_fields(&fields),
                legacy_inspect_shared_fields(st, &fields)
            );

            // Include the malformed row and confirm no error and exact match on valid fields.
            st.selected_keys.push("EDGE0004".into());
            let got = st.inspect_shared_fields(&["fUniform", "fBool", "fReal", "fNull"]);
            assert_eq!(
                got,
                vec![
                    SharedFieldSummary {
                        field: "fUniform".into(),
                        state: SharedFieldValue::Mixed(2), // "Same" + empty (missing/malformed)
                    },
                    SharedFieldSummary {
                        field: "fBool".into(),
                        state: SharedFieldValue::Mixed(2), // "true" + empty
                    },
                    SharedFieldSummary {
                        field: "fReal".into(),
                        state: SharedFieldValue::Mixed(2), // "1.0" + empty
                    },
                    SharedFieldSummary {
                        field: "fNull".into(),
                        state: SharedFieldValue::Empty,
                    },
                ]
            );

            // Exercise chunking well past SQLite's 999 bound-parameter limit.
            let mut many_keys = Vec::with_capacity(1100);
            in_tx(&*st.db, || {
                for i in 0..1100usize {
                    let k = format!("CH{:06}", i);
                    let pub_val = if i % 2 == 0 { "Nature" } else { " Nature " };
                    let raw = format!(
                        r#"{{"itemType":"journalArticle","publicationTitle":"{pub_val}","language":"en"}}"#
                    );
                    st.db.execute(
                        "INSERT INTO items(key, library_id, item_type, title, creators_summary, year, publication, date_added, date_modified, deleted, data) VALUES(?, ?, 'journalArticle', 'T', '', NULL, NULL, '2024-01-01T00:00:00Z', '2024-01-01T00:00:00Z', 0, ?)",
                        &[
                            SqlValue::Text(k.clone()),
                            SqlValue::Integer(USER_LIBRARY),
                            SqlValue::Text(raw),
                        ],
                    )?;
                    many_keys.push(k);
                }
                Ok(())
            })
            .unwrap();
            st.selected_keys = many_keys;
            let got = st.inspect_shared_fields(&["publicationTitle", "language", "extra"]);
            assert_eq!(
                got,
                legacy_inspect_shared_fields(st, &["publicationTitle", "language", "extra"])
            );
            assert_eq!(got[0].state, SharedFieldValue::Uniform("Nature".into()));
        });
    }

    #[gpui::test]
    fn bulk_edit_and_set_or_clear_use_one_transaction_and_rollback_on_error(
        cx: &mut TestAppContext,
    ) {
        use std::sync::Arc;
        use std::sync::atomic::{AtomicUsize, Ordering};
        use zn_base::error::{CoreError, CoreResult};
        use zn_base::traits::{SqlBackend, SqlRow};
        use zn_db::db::rusqlite_backend::RusqliteBackend;

        struct TxCounters {
            begins: AtomicUsize,
            commits: AtomicUsize,
            rollbacks: AtomicUsize,
            updates: AtomicUsize,
            item_txs: AtomicUsize,
            saw_item_update_in_tx: AtomicUsize,
            fail_on_update: AtomicUsize, // 0 = disabled, otherwise 1-based UPDATE index to fail
        }

        impl TxCounters {
            fn reset(&self, fail_on_update: usize) {
                self.begins.store(0, Ordering::SeqCst);
                self.commits.store(0, Ordering::SeqCst);
                self.rollbacks.store(0, Ordering::SeqCst);
                self.updates.store(0, Ordering::SeqCst);
                self.item_txs.store(0, Ordering::SeqCst);
                self.saw_item_update_in_tx.store(0, Ordering::SeqCst);
                self.fail_on_update.store(fail_on_update, Ordering::SeqCst);
            }
        }

        struct CountingDb {
            inner: RusqliteBackend,
            c: Arc<TxCounters>,
        }

        impl SqlBackend for CountingDb {
            fn query_rows(&self, sql: &str, params: &[SqlValue]) -> CoreResult<Vec<SqlRow>> {
                self.inner.query_rows(sql, params)
            }
            fn execute(&self, sql: &str, params: &[SqlValue]) -> CoreResult<usize> {
                if sql.starts_with("UPDATE items ") {
                    if self.c.saw_item_update_in_tx.swap(1, Ordering::SeqCst) == 0 {
                        self.c.item_txs.fetch_add(1, Ordering::SeqCst);
                    }
                    let n = self.c.updates.fetch_add(1, Ordering::SeqCst) + 1;
                    let target = self.c.fail_on_update.load(Ordering::SeqCst);
                    if target > 0 && n == target {
                        return Err(CoreError::Sql("injected failure".into()));
                    }
                }
                self.inner.execute(sql, params)
            }
            fn execute_batch(&self, sql: &str) -> CoreResult<()> {
                self.inner.execute_batch(sql)
            }
            fn last_insert_rowid(&self) -> CoreResult<i64> {
                self.inner.last_insert_rowid()
            }
            fn begin_transaction(&self) -> CoreResult<()> {
                self.c.begins.fetch_add(1, Ordering::SeqCst);
                self.c.saw_item_update_in_tx.store(0, Ordering::SeqCst);
                self.inner.begin_transaction()
            }
            fn commit(&self) -> CoreResult<()> {
                self.c.commits.fetch_add(1, Ordering::SeqCst);
                self.c.saw_item_update_in_tx.store(0, Ordering::SeqCst);
                self.inner.commit()
            }
            fn rollback(&self) -> CoreResult<()> {
                self.c.rollbacks.fetch_add(1, Ordering::SeqCst);
                self.c.saw_item_update_in_tx.store(0, Ordering::SeqCst);
                self.inner.rollback()
            }
        }

        let counters = Arc::new(TxCounters {
            begins: AtomicUsize::new(0),
            commits: AtomicUsize::new(0),
            rollbacks: AtomicUsize::new(0),
            updates: AtomicUsize::new(0),
            item_txs: AtomicUsize::new(0),
            saw_item_update_in_tx: AtomicUsize::new(0),
            fail_on_update: AtomicUsize::new(0),
        });
        let db = CountingDb {
            inner: RusqliteBackend::open_library(":memory:").unwrap(),
            c: Arc::clone(&counters),
        };
        let state = cx.update(|cx| {
            cx.new(|_| {
                AppState::open_with_backend(Box::new(db), ":memory:".into(), true, false).unwrap()
            })
        });

        state.update(cx, |st, cx| {
            let mut keys = Vec::new();
            for i in 0..4 {
                let mut m = Map::new();
                m.insert("itemType".into(), json!("journalArticle"));
                m.insert("title".into(), json!(format!("Paper {i}")));
                m.insert("publisher".into(), json!(format!("Pub{i}")));
                let k = create_item(&*st.db, &m, Some(USER_LIBRARY), CreateItemOptions::default())
                    .unwrap()
                    .data["key"]
                    .as_str()
                    .unwrap()
                    .to_owned();
                keys.push(k);
            }
            st.selected_keys = keys.clone();

            // 1. bulk_edit_field_across_selected uses ONE transaction for all item updates.
            counters.reset(0);
            assert_eq!(
                st.bulk_edit_field_across_selected("publisher", BulkFieldEditMode::Set, "MIT", cx),
                4
            );
            assert_eq!(counters.item_txs.load(Ordering::SeqCst), 1);
            assert_eq!(counters.updates.load(Ordering::SeqCst), 4);
            assert_eq!(counters.rollbacks.load(Ordering::SeqCst), 0);
            assert_eq!(st.undo_label(), Some("Batch Edit Publisher (4 items)"));

            // 2. Undo and Redo each use ONE transaction for all item updates and restore exact values.
            counters.reset(0);
            assert!(st.undo(cx));
            assert_eq!(counters.item_txs.load(Ordering::SeqCst), 1);
            assert_eq!(counters.updates.load(Ordering::SeqCst), 4);
            for (i, k) in keys.iter().enumerate() {
                assert_eq!(
                    get_item_detail(&*st.db, k).unwrap().unwrap().data["publisher"].as_str(),
                    Some(format!("Pub{i}").as_str())
                );
            }
            counters.reset(0);
            assert!(st.redo(cx));
            assert_eq!(counters.item_txs.load(Ordering::SeqCst), 1);
            assert_eq!(counters.updates.load(Ordering::SeqCst), 4);
            for k in &keys {
                assert_eq!(
                    get_item_detail(&*st.db, k).unwrap().unwrap().data["publisher"].as_str(),
                    Some("MIT")
                );
            }

            // 3. Error midway through bulk_edit_field_across_selected rolls back everything.
            let undo_before = st.undo_stack.undo_len();
            counters.reset(3);
            assert_eq!(
                st.bulk_edit_field_across_selected("publisher", BulkFieldEditMode::Set, "Broken", cx),
                0
            );
            assert_eq!(counters.item_txs.load(Ordering::SeqCst), 1);
            assert_eq!(counters.begins.load(Ordering::SeqCst), 1);
            assert_eq!(counters.commits.load(Ordering::SeqCst), 0);
            assert_eq!(counters.rollbacks.load(Ordering::SeqCst), 1);
            assert_eq!(st.undo_stack.undo_len(), undo_before);
            for k in &keys {
                assert_eq!(
                    get_item_detail(&*st.db, k).unwrap().unwrap().data["publisher"].as_str(),
                    Some("MIT")
                );
            }
            assert!(
                st.toasts
                    .last()
                    .is_some_and(|t| t.title.contains("Could not update") && t.kind == ToastKind::Error)
            );

            // 4. set_or_clear_field_on_items uses ONE transaction and rolls back on error.
            counters.reset(0);
            st.set_or_clear_field_on_items(&keys, "publisher", "Oxford", cx);
            assert_eq!(counters.item_txs.load(Ordering::SeqCst), 1);
            assert_eq!(counters.updates.load(Ordering::SeqCst), 4);
            for k in &keys {
                assert_eq!(
                    get_item_detail(&*st.db, k).unwrap().unwrap().data["publisher"].as_str(),
                    Some("Oxford")
                );
            }

            let undo_before = st.undo_stack.undo_len();
            counters.reset(2);
            st.set_or_clear_field_on_items(&keys, "publisher", "FailOx", cx);
            assert_eq!(counters.item_txs.load(Ordering::SeqCst), 1);
            assert_eq!(counters.begins.load(Ordering::SeqCst), 1);
            assert_eq!(counters.commits.load(Ordering::SeqCst), 0);
            assert_eq!(counters.rollbacks.load(Ordering::SeqCst), 1);
            assert_eq!(st.undo_stack.undo_len(), undo_before);
            for k in &keys {
                assert_eq!(
                    get_item_detail(&*st.db, k).unwrap().unwrap().data["publisher"].as_str(),
                    Some("Oxford")
                );
            }
        });
    }
}
