//! Duplicate merge session state (`core/src/duplicates/merge.ts`, `DuplicatesDialog.tsx`).
//!
//! Opening a set loads every version and the fields that differ. The person keeps one
//! master version, may pick which version's value each differing field keeps, and then
//! merges: tags, collections, child notes and attachments, and relations move to the
//! master, the other versions go to the Trash (nothing is erased) and the master records
//! them under `dc:replaces`. A set can also be marked "Not Duplicates" instead.

use std::collections::BTreeMap;

use gpui::Context;
use serde_json::{Map, Value};
use zn_base::error::{CoreError, CoreResult};
use zn_base::schema::get_schema;
use zn_base::traits::SqlBackend;
use zn_ops::duplicates::{
    get_duplicate_set_details, DuplicateSetDetails, ItemDetail as OpsItemDetail,
};

use super::AppState;
use crate::types::{ActiveDialog, ToastKind};

/// Fields that are never merged as metadata (the old app's `INTERNAL_FIELDS`).
const INTERNAL_FIELDS: [&str; 9] = [
    "key",
    "version",
    "dateAdded",
    "dateModified",
    "deleted",
    "parentItem",
    "tags",
    "collections",
    "relations",
];

/// Field order in the merge pane, the old app's `PRIORITY` (unknown fields keep name order).
const FIELD_PRIORITY: [&str; 17] = [
    "itemType",
    "title",
    "creators",
    "date",
    "publicationTitle",
    "bookTitle",
    "proceedingsTitle",
    "DOI",
    "ISBN",
    "volume",
    "issue",
    "pages",
    "publisher",
    "place",
    "url",
    "abstractNote",
    "extra",
];

fn is_internal_field(field: &str) -> bool {
    INTERNAL_FIELDS.contains(&field)
}

fn field_priority(field: &str) -> usize {
    FIELD_PRIORITY
        .iter()
        .position(|f| *f == field)
        .unwrap_or(FIELD_PRIORITY.len())
}

fn is_empty_value(value: Option<&Value>) -> bool {
    match value {
        None | Some(Value::Null) => true,
        Some(Value::String(s)) => s.is_empty(),
        Some(Value::Array(a)) => a.is_empty(),
        _ => false,
    }
}

fn data_str<'a>(data: &'a Map<String, Value>, field: &str) -> &'a str {
    data.get(field).and_then(Value::as_str).unwrap_or("")
}

/// Plain-language name of a field: the schema's English label, then a readable fallback.
pub fn field_label(field: &str) -> String {
    if field == "itemType" {
        return "Item Type".into();
    }
    if field == "creators" {
        return "Creators".into();
    }
    if let Some(label) = get_schema().field_labels.get(field) {
        return label.clone();
    }
    let mut out = String::with_capacity(field.len() + 4);
    for (i, ch) in field.chars().enumerate() {
        if ch.is_ascii_uppercase() && i > 0 {
            out.push(' ');
        }
        if i == 0 {
            out.extend(ch.to_uppercase());
        } else {
            out.push(ch);
        }
    }
    out
}

fn creator_text(creator: &Value) -> String {
    let Some(obj) = creator.as_object() else {
        return String::new();
    };
    let name = data_str(obj, "name");
    let joined = if name.is_empty() {
        let last = data_str(obj, "lastName");
        let first = data_str(obj, "firstName");
        match (last.is_empty(), first.is_empty()) {
            (false, false) => format!("{last}, {first}"),
            (false, true) => last.to_owned(),
            (true, false) => first.to_owned(),
            (true, true) => String::new(),
        }
    } else {
        name.to_owned()
    };
    let creator_type = data_str(obj, "creatorType");
    if creator_type.is_empty() || creator_type == "author" {
        joined
    } else {
        format!("{joined} ({creator_type})")
    }
}

/// Text the merge pane shows for a field's value (creators read as names, not JSON).
pub fn value_text(field: &str, value: Option<&Value>) -> String {
    let Some(value) = value else {
        return String::new();
    };
    if value.is_null() {
        return String::new();
    }
    if field == "creators" {
        if let Some(list) = value.as_array() {
            return list
                .iter()
                .map(creator_text)
                .filter(|s| !s.is_empty())
                .collect::<Vec<_>>()
                .join("; ");
        }
    }
    match value {
        Value::String(s) => s.clone(),
        other => serde_json::to_string(other).unwrap_or_default(),
    }
}

/// One version of the duplicate set, as the pane lists it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DuplicateMergeItem {
    pub key: String,
    pub title: String,
    pub date_added: String,
    pub attachments: usize,
    pub notes: usize,
}

/// One version's value for a differing field.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DuplicateMergeValue {
    pub key: String,
    pub text: String,
    pub empty: bool,
}

/// A field whose values differ across the set.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DuplicateMergeField {
    pub field: String,
    pub label: String,
    pub values: Vec<DuplicateMergeValue>,
}

/// What merging adds up from every version (tags, collections, children, relations).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DuplicateMergeUnion {
    pub tags: Vec<String>,
    pub collections: Vec<String>,
    pub children: usize,
    pub related: usize,
}

/// Loaded duplicate set with the person's master and per-field choices.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DuplicateMergeSession {
    /// Versions of the set, oldest first (Zotero's default master is the oldest).
    pub items: Vec<DuplicateMergeItem>,
    pub master_key: String,
    /// Differing fields in display order.
    pub fields: Vec<DuplicateMergeField>,
    /// Field name to the version whose value the merge keeps (defaults included).
    pub choices: BTreeMap<String, String>,
    /// Fields every version shares, as (label, value) in display order.
    pub identical: Vec<(String, String)>,
    pub union: DuplicateMergeUnion,
}

fn item_row(detail: &OpsItemDetail) -> DuplicateMergeItem {
    let title = data_str(&detail.data, "title");
    let attachments = detail
        .children
        .iter()
        .filter(|c| c.item_type == "attachment")
        .count();
    let notes = detail
        .children
        .iter()
        .filter(|c| c.item_type == "note")
        .count();
    DuplicateMergeItem {
        key: data_str(&detail.data, "key").to_owned(),
        title: if title.is_empty() {
            "(untitled)".into()
        } else {
            title.to_owned()
        },
        date_added: data_str(&detail.data, "dateAdded").to_owned(),
        attachments,
        notes,
    }
}

/// Default choice for one differing field: the master's value when it has one, else the
/// oldest version that does (the old app's `defaultChoices`).
fn default_choice(values: &[DuplicateMergeValue], master_key: &str) -> String {
    if values.iter().any(|v| v.key == master_key && !v.empty) {
        return master_key.to_owned();
    }
    values
        .iter()
        .find(|v| !v.empty)
        .map(|v| v.key.clone())
        .unwrap_or_else(|| master_key.to_owned())
}

fn default_choices(fields: &[DuplicateMergeField], master_key: &str) -> BTreeMap<String, String> {
    fields
        .iter()
        .map(|f| (f.field.clone(), default_choice(&f.values, master_key)))
        .collect()
}

fn identical_fields(details: &DuplicateSetDetails) -> Vec<(String, String)> {
    let differing: Vec<&str> = details
        .differing_fields
        .iter()
        .map(String::as_str)
        .collect();
    let mut fields: Vec<String> = Vec::new();
    let mut seen = std::collections::HashSet::new();
    for item in &details.items {
        for (field, value) in &item.data {
            if is_internal_field(field) || differing.contains(&field.as_str()) {
                continue;
            }
            if is_empty_value(Some(value)) {
                continue;
            }
            if seen.insert(field.clone()) {
                fields.push(field.clone());
            }
        }
    }
    fields.sort_by(|a, b| {
        field_priority(a)
            .cmp(&field_priority(b))
            .then_with(|| a.cmp(b))
    });
    let first = details.items.first().map(|i| &i.data);
    fields
        .into_iter()
        .map(|field| {
            let text = first
                .and_then(|data| data.get(&field))
                .map(|value| value_text(&field, Some(value)))
                .unwrap_or_default();
            (field_label(&field), text)
        })
        .collect()
}

fn union_summary(details: &DuplicateSetDetails) -> DuplicateMergeUnion {
    let mut tags: Vec<String> = Vec::new();
    let mut collections: Vec<String> = Vec::new();
    let mut related: Vec<String> = Vec::new();
    let mut children = 0;
    let own: std::collections::HashSet<&str> = details
        .items
        .iter()
        .filter_map(|i| i.data.get("key").and_then(Value::as_str))
        .collect();
    for item in &details.items {
        children += item.children.len();
        for tag in &item.tags {
            if !tags.contains(&tag.tag) {
                tags.push(tag.tag.clone());
            }
        }
        for collection in &item.collections {
            if !collections.contains(collection) {
                collections.push(collection.clone());
            }
        }
        for rel in item.related.iter().flatten() {
            if !own.contains(rel.key.as_str()) && !related.contains(&rel.key) {
                related.push(rel.key.clone());
            }
        }
    }
    tags.sort_by(|a, b| a.to_lowercase().cmp(&b.to_lowercase()));
    collections.sort();
    DuplicateMergeUnion {
        tags,
        collections,
        children,
        related: related.len(),
    }
}

fn differing_fields(details: &DuplicateSetDetails) -> Vec<DuplicateMergeField> {
    let mut fields: Vec<DuplicateMergeField> = details
        .differing_fields
        .iter()
        .filter(|f| !is_internal_field(f))
        .map(|field| DuplicateMergeField {
            field: field.clone(),
            label: field_label(field),
            values: details
                .items
                .iter()
                .map(|item| {
                    let value = item.data.get(field);
                    DuplicateMergeValue {
                        key: data_str(&item.data, "key").to_owned(),
                        text: value_text(field, value),
                        empty: is_empty_value(value),
                    }
                })
                .collect(),
        })
        .collect();
    fields.sort_by(|a, b| {
        field_priority(&a.field)
            .cmp(&field_priority(&b.field))
            .then_with(|| a.field.cmp(&b.field))
    });
    fields
}

/// Build the merge state for the given item keys (`get_duplicate_set_details` validates
/// that at least two top-level items of one writable library are given).
pub fn open_duplicate_merge_session(
    db: &dyn SqlBackend,
    keys: &[String],
) -> CoreResult<DuplicateMergeSession> {
    let details = get_duplicate_set_details(db, keys)?;
    Ok(session_from_details(details))
}

fn session_from_details(details: DuplicateSetDetails) -> DuplicateMergeSession {
    let items: Vec<DuplicateMergeItem> = details.items.iter().map(item_row).collect();
    let master_key = if items.iter().any(|i| i.key == details.default_master_key) {
        details.default_master_key.clone()
    } else {
        items.first().map(|i| i.key.clone()).unwrap_or_default()
    };
    let fields = differing_fields(&details);
    let choices = default_choices(&fields, &master_key);
    let identical = identical_fields(&details);
    let union = union_summary(&details);
    DuplicateMergeSession {
        items,
        master_key,
        fields,
        choices,
        identical,
        union,
    }
}

impl DuplicateMergeSession {
    /// The versions that move to the Trash (every version but the master).
    pub fn other_keys(&self) -> Vec<String> {
        self.items
            .iter()
            .filter(|i| i.key != self.master_key)
            .map(|i| i.key.clone())
            .collect()
    }

    pub fn master_item(&self) -> Option<&DuplicateMergeItem> {
        self.items.iter().find(|i| i.key == self.master_key)
    }

    /// Heading of the set: the master's title, else the oldest version's.
    pub fn title(&self) -> String {
        self.master_item()
            .or_else(|| self.items.first())
            .map(|i| i.title.clone())
            .unwrap_or_default()
    }

    /// The version whose value the merge keeps for `field`.
    pub fn choice_for(&self, field: &str) -> Option<&str> {
        self.choices.get(field).map(String::as_str)
    }

    /// Pick the version whose value the merge keeps for `field`.
    pub fn choose(&mut self, field: &str, source_key: &str) -> bool {
        let Some(entry) = self.fields.iter().find(|f| f.field == field) else {
            return false;
        };
        if !entry.values.iter().any(|v| v.key == source_key) {
            return false;
        }
        self.choices.insert(field.to_owned(), source_key.to_owned());
        true
    }

    /// Keep the master version instead (resets the field to its default choice).
    pub fn reset_choice(&mut self, field: &str) -> bool {
        let Some(entry) = self.fields.iter().find(|f| f.field == field) else {
            return false;
        };
        let default = default_choice(&entry.values, &self.master_key);
        self.choices.insert(field.to_owned(), default);
        true
    }

    /// Make `key` the master; every field choice goes back to its default for that master.
    pub fn set_master(&mut self, key: &str) -> bool {
        if !self.items.iter().any(|i| i.key == key) {
            return false;
        }
        self.master_key = key.to_owned();
        self.choices = default_choices(&self.fields, key);
        true
    }

    /// The merge request: master, the versions to move to the Trash, and field choices.
    pub fn merge_input(&self) -> (Option<String>, Vec<String>, BTreeMap<String, String>) {
        (
            Some(self.master_key.clone()),
            self.other_keys(),
            self.choices.clone(),
        )
    }
}

/// User-facing message for a core error (HTTP errors carry the plain-language reason).
pub fn core_error_message(err: &CoreError) -> String {
    match err {
        CoreError::Http { message, .. } => message.clone(),
        other => other.to_string(),
    }
}

impl AppState {
    /// Load a duplicate set into the merge pane. `keys` may be a detected set or any
    /// hand-picked selection of two or more top-level items of one library.
    pub fn open_merge_items(&mut self, keys: Vec<String>, cx: &mut Context<Self>) {
        if !self.guard_writable(cx) {
            return;
        }
        match open_duplicate_merge_session(&*self.db, &keys) {
            Ok(session) => {
                self.duplicate_merge = Some(session);
                self.open_dialog = Some(ActiveDialog::DuplicateMerge);
            }
            Err(err) => {
                self.toast(
                    zn_i18n::t(zn_i18n::MsgId::ToastOpenTheseItemsErr).to_string(),
                    Some(core_error_message(&err)),
                    ToastKind::Error,
                    cx,
                );
            }
        }
        cx.notify();
    }

    /// Keep the clicked version (the master) and reset the field choices to its values.
    pub fn pick_duplicate_master(&mut self, key: &str, cx: &mut Context<Self>) {
        if let Some(session) = self.duplicate_merge.as_mut() {
            if session.set_master(key) {
                cx.notify();
            }
        }
    }

    /// Keep the clicked version's value for one differing field.
    pub fn pick_duplicate_value(&mut self, field: &str, key: &str, cx: &mut Context<Self>) {
        if let Some(session) = self.duplicate_merge.as_mut() {
            if session.choose(field, key) {
                cx.notify();
            }
        }
    }

    /// Keep the master version's value for one differing field.
    pub fn reset_duplicate_value(&mut self, field: &str, cx: &mut Context<Self>) {
        if let Some(session) = self.duplicate_merge.as_mut() {
            if session.reset_choice(field) {
                cx.notify();
            }
        }
    }

    /// Record the set as "Not Duplicates" so future scans skip it. Nothing is changed
    /// or removed from the library.
    pub fn mark_duplicate_set_not_duplicates(&mut self, cx: &mut Context<Self>) {
        if !self.guard_writable(cx) {
            return;
        }
        let keys: Vec<String> = match self.duplicate_merge.as_ref() {
            Some(session) => session.items.iter().map(|i| i.key.clone()).collect(),
            None => return,
        };
        if keys.len() < 2 {
            return;
        }
        match zn_services::mark_set_not_duplicates(&*self.db, &keys) {
            Ok(()) => {
                self.services.acknowledge_db_self_write();
                self.items_changed(&keys);
                self.record_cannot_undo(zn_i18n::MsgId::ChromeNotDuplicates, &keys);
                let marked: std::collections::HashSet<&str> =
                    keys.iter().map(String::as_str).collect();
                self.duplicate_groups
                    .retain(|g| !g.keys.iter().all(|k| marked.contains(k.as_str())));
                self.duplicate_count = self.duplicate_groups.len() as i64;
                self.duplicate_merge = None;
                self.refresh_duplicates_async(cx);
                self.toast(
                    zn_i18n::t(zn_i18n::MsgId::ToastMarkedNotDuplicates).to_string(),
                    None,
                    ToastKind::Success,
                    cx,
                );
            }
            Err(err) => {
                self.toast(
                    zn_i18n::t(zn_i18n::MsgId::ToastMarkNotDuplicatesErr).to_string(),
                    Some(err.to_string()),
                    ToastKind::Error,
                    cx,
                );
            }
        }
        cx.notify();
    }

    /// Merge the loaded set: the master keeps its place, the other versions move to the
    /// Trash, and their tags, collections, notes, attachments and relations move to the
    /// master. The master records them under `dc:replaces`.
    pub fn merge_duplicate_items_now(&mut self, cx: &mut Context<Self>) {
        if !self.guard_writable(cx) {
            return;
        }
        let Some(session) = self.duplicate_merge.clone() else {
            return;
        };
        let count = session.items.len();
        let (master_key, other_keys, field_choices) = session.merge_input();
        let trashed_keys = other_keys.clone();
        match zn_services::merge_duplicate_set(&*self.db, master_key, other_keys, field_choices) {
            Ok(detail) => {
                self.services.acknowledge_db_self_write();
                self.record_cannot_undo(zn_i18n::MsgId::ChromeMergeDuplicatesTitle, &trashed_keys);
                self.duplicate_merge = None;
                let trashed: std::collections::HashSet<&str> =
                    trashed_keys.iter().map(String::as_str).collect();
                for group in &mut self.duplicate_groups {
                    group.keys.retain(|k| !trashed.contains(k.as_str()));
                }
                self.duplicate_groups.retain(|g| g.keys.len() >= 2);
                self.duplicate_count = self.duplicate_groups.len() as i64;
                let master = detail
                    .data
                    .get("key")
                    .and_then(Value::as_str)
                    .map(str::to_owned)
                    .unwrap_or_default();
                if self.async_ui_ops_ok() {
                    if !master.is_empty() {
                        self.selected_keys = vec![master.clone()];
                        self.primary_selected = Some(master);
                        self.invalidate_selection_cache();
                        self.sync_services_selection();
                    }
                    self.reload_all_async(cx);
                } else {
                    self.reload_all_sync();
                    if !master.is_empty() {
                        if let Some(index) = self.items.iter().position(|i| i.key == master) {
                            self.focus_index = index;
                        }
                        self.selected_keys = vec![master.clone()];
                        self.primary_selected = Some(master);
                        self.invalidate_selection_cache();
                        self.load_selected_detail_sync();
                        self.sync_services_selection();
                    }
                    if !self.list_load.duplicates_loaded {
                        self.refresh_duplicates();
                    }
                }
                self.toast(
                    zn_i18n::tf(zn_i18n::MsgId::ToastMergedDuplicateItems, &[("count", zn_i18n::Arg::Int(count as i64))]),
                    None,
                    ToastKind::Success,
                    cx,
                );
            }
            Err(err) => {
                self.toast(
                    zn_i18n::t(zn_i18n::MsgId::ToastMergeItemsErr).to_string(),
                    Some(err.to_string()),
                    ToastKind::Error,
                    cx,
                );
            }
        }
        cx.notify();
    }

    /// Close the merge pane and forget the loaded set (nothing is written).
    pub fn close_duplicate_merge(&mut self, cx: &mut Context<Self>) {
        self.duplicate_merge = None;
        self.open_dialog = None;
        cx.notify();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn value(key: &str, text: &str) -> DuplicateMergeValue {
        DuplicateMergeValue {
            key: key.into(),
            text: text.into(),
            empty: text.is_empty(),
        }
    }

    fn field(name: &str, values: Vec<DuplicateMergeValue>) -> DuplicateMergeField {
        DuplicateMergeField {
            field: name.into(),
            label: field_label(name),
            values,
        }
    }

    fn session(fields: Vec<DuplicateMergeField>) -> DuplicateMergeSession {
        let items = ["AAAA0001", "AAAA0002"]
            .iter()
            .map(|k| DuplicateMergeItem {
                key: (*k).into(),
                title: format!("Version {k}"),
                date_added: String::new(),
                attachments: 0,
                notes: 0,
            })
            .collect();
        let choices = default_choices(&fields, "AAAA0001");
        DuplicateMergeSession {
            items,
            master_key: "AAAA0001".into(),
            fields,
            choices,
            identical: Vec::new(),
            union: DuplicateMergeUnion::default(),
        }
    }

    #[test]
    fn default_choice_keeps_the_masters_value_unless_it_is_empty() {
        let fields = vec![field(
            "title",
            vec![
                value("AAAA0001", "Master title"),
                value("AAAA0002", "Other title"),
            ],
        )];
        let s = session(fields);
        assert_eq!(s.choice_for("title"), Some("AAAA0001"));

        let fields = vec![field(
            "publicationTitle",
            vec![value("AAAA0001", ""), value("AAAA0002", "The Lancet")],
        )];
        let s = session(fields);
        assert_eq!(
            s.choice_for("publicationTitle"),
            Some("AAAA0002"),
            "an empty master value is filled from the oldest version that has one"
        );
    }

    #[test]
    fn picking_a_version_and_switching_master_resets_the_field_choices() {
        let fields = vec![
            field(
                "title",
                vec![
                    value("AAAA0001", "Master title"),
                    value("AAAA0002", "Other title"),
                ],
            ),
            field(
                "DOI",
                vec![value("AAAA0001", "10.1/a"), value("AAAA0002", "10.1/b")],
            ),
        ];
        let mut s = session(fields);
        assert!(s.choose("title", "AAAA0002"));
        assert_eq!(s.choice_for("title"), Some("AAAA0002"));
        assert!(
            !s.choose("title", "NOPE0000"),
            "unknown versions are rejected"
        );
        assert_eq!(s.other_keys(), ["AAAA0002"]);
        assert!(s.set_master("AAAA0002"));
        assert_eq!(s.choice_for("title"), Some("AAAA0002"));
        assert_eq!(s.choice_for("DOI"), Some("AAAA0002"));
        assert_eq!(s.other_keys(), ["AAAA0001"]);
        let (master, others, choices) = s.merge_input();
        assert_eq!(master.as_deref(), Some("AAAA0002"));
        assert_eq!(others, ["AAAA0001"]);
        assert_eq!(choices.get("title").map(String::as_str), Some("AAAA0002"));
    }

    #[test]
    fn reset_choice_returns_to_the_default() {
        let fields = vec![field(
            "title",
            vec![
                value("AAAA0001", "Master title"),
                value("AAAA0002", "Other title"),
            ],
        )];
        let mut s = session(fields);
        assert!(s.choose("title", "AAAA0002"));
        assert!(s.reset_choice("title"));
        assert_eq!(s.choice_for("title"), Some("AAAA0001"));
        assert!(!s.reset_choice("nonsense"));
    }

    #[test]
    fn field_labels_are_plain_words() {
        assert_eq!(field_label("itemType"), "Item Type");
        assert_eq!(field_label("creators"), "Creators");
        assert!(!field_label("publicationTitle").contains("publicationTitle"));
    }

    #[test]
    fn creators_read_as_names_and_empty_values_as_nothing() {
        let creators = serde_json::json!([
            { "creatorType": "author", "firstName": "Jane", "lastName": "Smith" },
            { "creatorType": "editor", "name": "Alan Jones" }
        ]);
        assert_eq!(
            value_text("creators", Some(&creators)),
            "Smith, Jane; Alan Jones (editor)"
        );
        assert_eq!(value_text("title", None), "");
        assert_eq!(value_text("volume", Some(&serde_json::json!("8"))), "8");
    }
}
