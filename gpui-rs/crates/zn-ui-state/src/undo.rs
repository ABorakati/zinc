//! Global bounded Undo / Redo stack for library mutations.
//!
//! Pure Rust with zero OS or thread dependencies; compiles cleanly on `wasm32-unknown-unknown`.

use std::collections::HashSet;

use serde_json::{Map, Value};
use zn_base::traits::SqlBackend;
use zn_db::db::annotations::{delete_annotations, upsert_annotations};
use zn_db::db::collections::{
    CreateCollectionOptions, UpdateCollectionPatch, add_items_to_collection, create_collection, delete_collection,
    remove_items_from_collection, update_collection,
};
use zn_db::db::items::{apply_related_pairs, patch_item_in_tx, set_items_deleted};
use zn_db::db::keys::{NoTxDb, in_tx, resolve_now_iso};
use zn_db::db::libraries::{library_of_collection, library_of_item};
use zn_db::db::tags::{add_tag_to_items, remove_tag_from_items};
use zn_search::searches::store::{
    create_saved_search, delete_saved_search, get_saved_search, update_saved_search,
};

use crate::backend::SystemClock;

/// Maximum number of undo entries retained in [`UndoStack`] before the oldest is dropped.
pub const MAX_UNDO_ENTRIES: usize = 100;

/// Before/after snapshot of a single field on a single item.
#[derive(Debug, Clone, PartialEq)]
pub struct ItemFieldSnapshot {
    pub item_key: String,
    pub field: String,
    pub before: Option<Value>,
    pub after: Option<Value>,
}

/// Snapshot of a deleted collection (ordered parent-before-child) for Undo/Redo.
#[derive(Debug, Clone, PartialEq)]
pub struct DeletedCollectionSnapshot {
    pub key: String,
    pub name: String,
    pub parent_key: Option<String>,
    pub library_id: i64,
    pub item_keys: Vec<String>,
}

/// Reversible mutation stored inside an [`UndoEntry`].
#[derive(Debug, Clone, PartialEq)]
pub enum UndoAction {
    /// One or more field edits across one or more items (covers single edits and batch edits).
    ItemFieldEdits { changes: Vec<ItemFieldSnapshot> },
    /// Adding or removing items from a collection.
    CollectionMembership {
        collection_key: String,
        item_keys: Vec<String>,
        added: bool,
    },
    /// Renaming a collection or moving it below another one: the name and the parent before and after.
    CollectionEdit {
        key: String,
        before: (String, Option<String>),
        after: (String, Option<String>),
    },
    /// Creating, changing or deleting a saved search.
    SavedSearch { key: String, before: Option<Value>, after: Option<Value> },
    /// Renaming, merging or deleting tags, and changing their colours.
    Tags(zn_ops::maintenance::TagChange),
    /// Renaming files.
    FileRename { db_file: String, files: Vec<zn_db::files::zotmoov::RenamedFile> },
    /// Several changes that the user made in one step.
    Group(Vec<UndoAction>),
    /// Adding or removing a tag across one or more items.
    TagMembership {
        tag: String,
        item_keys: Vec<String>,
        added: bool,
    },
    /// Adding or removing symmetric item relations.
    RelatedPairs {
        pairs: Vec<(String, String)>,
        added: bool,
    },
    /// Moving items to Trash (`trashed = true`) or restoring them (`trashed = false`).
    TrashToggle {
        item_keys: Vec<String>,
        trashed: bool,
    },
    /// Creating, editing, or deleting a reader annotation.
    ReaderAnnotation {
        att_key: String,
        before: Option<Value>,
        after: Option<Value>,
    },
    /// Deleting a collection (and any nested subcollections) along with their memberships.
    DeleteCollection {
        collections: Vec<DeletedCollectionSnapshot>,
    },
    /// A change that Zinc cannot undo. It is recorded so that Undo says so, instead of taking back an older change.
    CannotUndo { item_keys: Vec<String> },
    /// Opt-in plugin-provided reversible action.
    PluginCustom {
        plugin_id: String,
        undo_payload: String,
        redo_payload: String,
    },
}

impl UndoAction {
    /// Whether nothing in the list of papers changes but the items of [`Self::item_keys`].
    pub(crate) fn only_changes_items(&self) -> bool {
        match self {
            Self::ItemFieldEdits { .. }
            | Self::CollectionMembership { .. }
            | Self::TagMembership { .. }
            | Self::TrashToggle { .. }
            | Self::DeleteCollection { .. } => true,
            Self::Group(actions) => actions.iter().all(Self::only_changes_items),
            _ => false,
        }
    }

    /// The keys of the items or attachments this action writes to.
    pub(crate) fn item_keys(&self) -> Box<dyn Iterator<Item = &str> + '_> {
        let (changes, keys, pairs, attachment): (
            &[ItemFieldSnapshot],
            &[String],
            &[(String, String)],
            Option<&String>,
        ) = match self {
            Self::ItemFieldEdits { changes } => (changes, &[], &[], None),
            Self::CollectionMembership { item_keys, .. }
            | Self::TagMembership { item_keys, .. }
            | Self::TrashToggle { item_keys, .. }
            | Self::CannotUndo { item_keys } => (&[], item_keys, &[], None),
            Self::RelatedPairs { pairs, .. } => (&[], &[], pairs, None),
            Self::ReaderAnnotation { att_key, .. } => (&[], &[], &[], Some(att_key)),
            Self::DeleteCollection { .. }
            | Self::CollectionEdit { .. }
            | Self::SavedSearch { .. }
            | Self::Tags(_)
            | Self::FileRename { .. }
            | Self::Group(_)
            | Self::PluginCustom { .. } => (&[], &[], &[], None),
        };
        let fields = changes.iter().map(|change| change.item_key.as_str());
        Box::new(fields
            .chain(keys.iter().map(String::as_str))
            .chain(pairs.iter().flat_map(|(a, b)| [a.as_str(), b.as_str()]))
            .chain(attachment.map(String::as_str))
            .chain(match self {
                Self::DeleteCollection { collections } => collections
                    .iter()
                    .flat_map(|c| c.item_keys.iter().map(String::as_str))
                    .collect::<Vec<_>>(),
                Self::Tags(change) => {
                    change.removed.iter().chain(&change.added).map(|row| row.item_key.as_str()).collect()
                }
                Self::FileRename { files, .. } => files.iter().map(|file| file.key.as_str()).collect(),
                Self::Group(actions) => actions
                    .iter()
                    .flat_map(|action| -> Box<dyn Iterator<Item = &str>> { Box::new(action.item_keys()) })
                    .collect(),
                _ => Vec::new(),
            }))
    }

    /// The libraries of the collections this action writes to.
    pub(crate) fn collection_libraries(&self, db: &dyn SqlBackend) -> Vec<i64> {
        match self {
            Self::DeleteCollection { collections } => collections.iter().map(|c| c.library_id).collect(),
            Self::CollectionEdit { key, .. } | Self::CollectionMembership { collection_key: key, .. } => {
                library_of_collection(db, key).ok().flatten().into_iter().collect()
            }
            Self::Group(actions) => actions.iter().flat_map(|action| action.collection_libraries(db)).collect(),
            _ => Vec::new(),
        }
    }
}

/// A labeled reversible action in the global undo/redo stack.
#[derive(Debug, Clone, PartialEq)]
pub struct UndoEntry {
    pub label: String,
    pub action: UndoAction,
}

/// Bounded FIFO-evicting undo/redo history (default cap: [`MAX_UNDO_ENTRIES`]).
#[derive(Debug, Clone)]
pub struct UndoStack {
    undo_entries: Vec<UndoEntry>,
    redo_entries: Vec<UndoEntry>,
    max_entries: usize,
    /// How many changes were recorded, to see whether there are new ones since an undo started.
    recorded: usize,
}

impl Default for UndoStack {
    fn default() -> Self {
        Self::new()
    }
}

impl UndoStack {
    pub fn new() -> Self {
        Self::with_capacity(MAX_UNDO_ENTRIES)
    }

    pub fn with_capacity(max_entries: usize) -> Self {
        Self {
            undo_entries: Vec::new(),
            redo_entries: Vec::new(),
            max_entries: max_entries.max(1),
            recorded: 0,
        }
    }

    /// Record a new reversible action. Clears the redo stack and evicts the oldest entry if full.
    /// The same change that cannot be undone, several times in a row, stays one entry.
    pub fn push(&mut self, label: impl Into<String>, action: UndoAction) {
        self.redo_entries.clear();
        self.recorded += 1;
        let label = label.into();
        if let (UndoAction::CannotUndo { item_keys: new }, Some(last)) = (&action, self.undo_entries.last_mut())
            && let UndoAction::CannotUndo { item_keys } = &mut last.action
            && last.label == label
        {
            item_keys.extend(new.iter().filter(|key| !item_keys.contains(key)).cloned().collect::<Vec<_>>());
            return;
        }
        if self.undo_entries.len() >= self.max_entries {
            let overflow = self.undo_entries.len() + 1 - self.max_entries;
            self.undo_entries.drain(0..overflow);
        }
        self.undo_entries.push(UndoEntry { label, action });
    }

    pub fn undo_label(&self) -> Option<&str> {
        self.undo_entries.last().map(|e| e.label.as_str())
    }

    /// Whether the last change is one that Zinc cannot undo.
    pub fn last_cannot_be_undone(&self) -> bool {
        self.undo_entries.last().is_some_and(|e| matches!(e.action, UndoAction::CannotUndo { .. }))
    }

    pub fn redo_label(&self) -> Option<&str> {
        self.redo_entries.last().map(|e| e.label.as_str())
    }

    pub fn can_undo(&self) -> bool {
        !self.undo_entries.is_empty()
    }

    pub fn can_redo(&self) -> bool {
        !self.redo_entries.is_empty()
    }

    pub fn undo_len(&self) -> usize {
        self.undo_entries.len()
    }

    pub fn redo_len(&self) -> usize {
        self.redo_entries.len()
    }

    pub fn clear(&mut self) {
        self.undo_entries.clear();
        self.redo_entries.clear();
    }

    /// Pop the most recent undo entry without modifying the redo stack (call [`Self::push_redo`]
    /// after applying, or [`Self::restore_undo`] on failure).
    pub(crate) fn take_undo(&mut self) -> Option<UndoEntry> {
        self.undo_entries.pop()
    }

    pub(crate) fn restore_undo(&mut self, entry: UndoEntry) {
        if self.undo_entries.len() >= self.max_entries {
            let overflow = self.undo_entries.len() + 1 - self.max_entries;
            self.undo_entries.drain(0..overflow);
        }
        self.undo_entries.push(entry);
    }

    pub(crate) fn recorded(&self) -> usize {
        self.recorded
    }

    /// Put an entry back below the `newer` changes that the user made while it was redone in the background.
    pub(crate) fn restore_undo_below(&mut self, entry: UndoEntry, newer: usize) {
        let at = self.undo_entries.len().saturating_sub(newer);
        self.undo_entries.insert(at, entry);
        if self.undo_entries.len() > self.max_entries {
            self.undo_entries.remove(0);
        }
    }

    pub(crate) fn push_redo(&mut self, entry: UndoEntry) {
        if self.redo_entries.len() >= self.max_entries {
            let overflow = self.redo_entries.len() + 1 - self.max_entries;
            self.redo_entries.drain(0..overflow);
        }
        self.redo_entries.push(entry);
    }

    /// Pop the most recent redo entry without modifying the undo stack (call
    /// [`Self::restore_undo`] after applying, or [`Self::push_redo`] on failure).
    pub(crate) fn take_redo(&mut self) -> Option<UndoEntry> {
        self.redo_entries.pop()
    }
}

/// Apply `action` to `db` in either undo (`is_redo = false`) or redo (`is_redo = true`)
/// direction. Returns the list of affected item/attachment keys that should be reindexed.
pub fn apply_undo_action(
    db: &dyn SqlBackend,
    action: &UndoAction,
    is_redo: bool,
) -> Result<Vec<String>, String> {
    if !matches!(action, UndoAction::Group(_) | UndoAction::DeleteCollection { .. }) {
        return apply_step(db, action, is_redo);
    }
    // These take several steps: all of them or none.
    db.begin_transaction().map_err(|e| e.to_string())?;
    match apply_step(&NoTxDb(db), action, is_redo) {
        Ok(touched) => db.commit().map(|()| touched).map_err(|e| e.to_string()),
        Err(err) => {
            let _ = db.rollback();
            Err(err)
        }
    }
}

fn apply_step(db: &dyn SqlBackend, action: &UndoAction, is_redo: bool) -> Result<Vec<String>, String> {
    let mut touched = Vec::new();
    match action {
        UndoAction::ItemFieldEdits { changes } => {
            let now = resolve_now_iso(db, None);
            let mut seen: HashSet<&str> = HashSet::with_capacity(changes.len());
            in_tx(db, || {
                let iter: Box<dyn Iterator<Item = &ItemFieldSnapshot>> = if is_redo {
                    Box::new(changes.iter())
                } else {
                    Box::new(changes.iter().rev())
                };
                for snap in iter {
                    let target = if is_redo { &snap.after } else { &snap.before };
                    let value = target.clone().unwrap_or_else(|| Value::String(String::new()));
                    let mut patch = Map::new();
                    patch.insert(snap.field.clone(), value);
                    patch_item_in_tx(db, &snap.item_key, &patch, Some(&now))?;
                    if seen.insert(snap.item_key.as_str()) {
                        touched.push(snap.item_key.clone());
                    }
                }
                Ok(())
            })
            .map_err(|e| e.to_string())?;
        }
        UndoAction::CollectionMembership {
            collection_key,
            item_keys,
            added,
        } => {
            if !item_keys.is_empty() {
                let should_add = if is_redo { *added } else { !*added };
                if should_add {
                    add_items_to_collection(db, collection_key, item_keys)
                        .map_err(|e| e.to_string())?;
                } else {
                    remove_items_from_collection(db, collection_key, item_keys)
                        .map_err(|e| e.to_string())?;
                }
                touched.extend(item_keys.iter().cloned());
            }
        }
        UndoAction::TagMembership {
            tag,
            item_keys,
            added,
        } => {
            if !item_keys.is_empty() {
                let should_add = if is_redo { *added } else { !*added };
                let changed = if should_add {
                    add_tag_to_items(db, item_keys, tag)
                } else {
                    remove_tag_from_items(db, item_keys, tag)
                }
                .map_err(|e| e.to_string())?;
                touched.extend(changed);
            }
        }
        UndoAction::RelatedPairs { pairs, added } => {
            if !pairs.is_empty() {
                let should_add = if is_redo { *added } else { !*added };
                apply_related_pairs(db, pairs, should_add).map_err(|e| e.to_string())?;
                let mut seen = HashSet::new();
                for (a, b) in pairs {
                    if seen.insert(a.as_str()) {
                        touched.push(a.clone());
                    }
                    if seen.insert(b.as_str()) {
                        touched.push(b.clone());
                    }
                }
            }
        }
        UndoAction::TrashToggle { item_keys, trashed } => {
            if !item_keys.is_empty() {
                let target_deleted = if is_redo { *trashed } else { !*trashed };
                let changes =
                    set_items_deleted(db, item_keys, target_deleted).map_err(|e| e.to_string())?;
                for c in changes {
                    if let Some(pk) = c.parent_key {
                        if !touched.contains(&pk) {
                            touched.push(pk);
                        }
                    }
                }
            }
        }
        UndoAction::ReaderAnnotation {
            att_key,
            before,
            after,
        } => {
            let target = if is_redo { after } else { before };
            let previous = if is_redo { before } else { after };
            if let Some(val) = target {
                upsert_annotations(db, att_key, std::slice::from_ref(val))
                    .map_err(|e| e.to_string())?;
            } else if let Some(prev_key) = previous
                .as_ref()
                .and_then(|v| v.get("id"))
                .and_then(Value::as_str)
            {
                delete_annotations(db, att_key, &[prev_key.to_owned()])
                    .map_err(|e| e.to_string())?;
            }
            touched.push(att_key.clone());
        }
        UndoAction::DeleteCollection { collections } => {
            if is_redo {
                if let Some(root) = collections.first() {
                    delete_collection(db, &root.key).map_err(|e| e.to_string())?;
                }
            } else {
                for col in collections {
                    create_collection(
                        db,
                        &col.name,
                        col.parent_key.as_deref(),
                        Some(col.library_id),
                        CreateCollectionOptions {
                            key: Some(col.key.clone()),
                        },
                    )
                    .map_err(|e| e.to_string())?;
                    // An item that was erased since then cannot come back, but the collection and the others can.
                    let mut left = Vec::with_capacity(col.item_keys.len());
                    for key in &col.item_keys {
                        if library_of_item(db, key).map_err(|e| e.to_string())? == Some(col.library_id) {
                            left.push(key.clone());
                        }
                    }
                    if !left.is_empty() {
                        add_items_to_collection(db, &col.key, &left).map_err(|e| e.to_string())?;
                    }
                }
            }
            for col in collections {
                for k in &col.item_keys {
                    if !touched.contains(k) {
                        touched.push(k.clone());
                    }
                }
            }
        }
        UndoAction::CollectionEdit { key, before, after } => {
            let (name, parent) = if is_redo { after } else { before };
            // Only what the change was: the other part may have a newer value from a sync.
            let patch = UpdateCollectionPatch {
                name: (before.0 != after.0).then(|| name.clone()),
                parent_key: (before.1 != after.1).then(|| parent.clone()),
            };
            update_collection(db, key, patch).map_err(|e| e.to_string())?;
        }
        UndoAction::SavedSearch { key, before, after } => {
            let exists = get_saved_search(db, key).map_err(|e| e.to_string())?.is_some();
            match (if is_redo { after } else { before }, exists) {
                (Some(search), true) => update_saved_search(db, key, search, &SystemClock).map(drop),
                (Some(search), false) => create_saved_search(db, search, &SystemClock).map(drop),
                (None, true) => delete_saved_search(db, key),
                (None, false) => Ok(()),
            }
            .map_err(|e| e.to_string())?;
        }
        UndoAction::Tags(change) => {
            touched = zn_ops::maintenance::apply_tag_change(db, change, !is_redo).map_err(|e| e.to_string())?;
        }
        #[cfg(target_arch = "wasm32")]
        UndoAction::FileRename { .. } => return Err("Files can be renamed only in the desktop app.".to_owned()),
        #[cfg(not(target_arch = "wasm32"))]
        UndoAction::FileRename { db_file, files } => {
            let (plan, report) = zn_db::files::zotmoov::run_rename_back(db, Some(db_file), files, !is_redo)
                .map_err(|e| e.to_string())?;
            let failed: Vec<_> = report.failed.iter().map(|f| (&f.key, &f.error)).collect();
            let problems = || failed.iter().copied().chain(report.skipped.iter().map(|s| (&s.key, &s.reason)));
            touched.extend(plan.items.iter().filter(|i| problems().all(|(key, _)| *key != i.key)).map(|i| i.key.clone()));
            if touched.is_empty() {
                return Err(problems().next().map(|(_, why)| why.clone()).unwrap_or_default());
            }
        }
        UndoAction::Group(actions) => {
            let mut steps: Vec<&UndoAction> = actions.iter().collect();
            if !is_redo {
                steps.reverse();
            }
            for step in steps {
                touched.extend(apply_step(db, step, is_redo)?);
            }
        }
        UndoAction::CannotUndo { .. } => {}
        UndoAction::PluginCustom { .. } => {
            // Plugin custom undo/redo hooks are dispatched by the caller / plugin host.
        }
    }
    Ok(touched)
}

#[cfg(all(test, not(target_arch = "wasm32")))]
mod tests {
    use serde_json::json;
    use zn_db::db::collections::create_collection;
    use zn_db::db::collections::CreateCollectionOptions;
    use zn_db::db::items::{create_item, get_item_detail, patch_item, CreateItemOptions};
    use zn_db::db::libraries::USER_LIBRARY;
    use zn_db::db::rusqlite_backend::RusqliteBackend;
    use zn_db::db::tags::add_tags;

    use super::*;

    fn make_article(db: &dyn SqlBackend, title: &str) -> String {
        let mut map = Map::new();
        map.insert("itemType".into(), json!("journalArticle"));
        map.insert("title".into(), json!(title));
        let det = create_item(db, &map, Some(USER_LIBRARY), CreateItemOptions::default()).unwrap();
        det.data
            .get("key")
            .and_then(Value::as_str)
            .unwrap()
            .to_owned()
    }

    /// A collection with two papers that was deleted together with them.
    fn deleted_with_its_papers(db: &dyn SqlBackend) -> (UndoAction, String, String, String) {
        let (ka, kb) = (make_article(db, "First"), make_article(db, "Second"));
        let coll = create_collection(db, "Reading", None, Some(USER_LIBRARY), CreateCollectionOptions::default()).unwrap().key;
        add_items_to_collection(db, &coll, &[ka.clone(), kb.clone()]).unwrap();
        let action = UndoAction::Group(vec![
            UndoAction::TrashToggle { item_keys: vec![ka.clone(), kb.clone()], trashed: true },
            UndoAction::DeleteCollection {
                collections: vec![DeletedCollectionSnapshot {
                    key: coll.clone(),
                    name: "Reading".into(),
                    parent_key: None,
                    library_id: USER_LIBRARY,
                    item_keys: vec![ka.clone(), kb.clone()],
                }],
            },
        ]);
        apply_undo_action(db, &action, true).unwrap();
        (action, coll, ka, kb)
    }

    fn count(db: &dyn SqlBackend, sql: &str) -> i64 {
        db.query_rows(sql, &[]).unwrap()[0].get_i64("n").unwrap()
    }

    #[test]
    fn a_deleted_collection_comes_back_without_a_paper_that_was_erased() {
        let db = RusqliteBackend::open_library(":memory:").unwrap();
        let (action, coll, ka, kb) = deleted_with_its_papers(&db);
        db.execute("DELETE FROM items WHERE key = ?", &[zn_base::traits::SqlValue::Text(ka)]).unwrap();
        apply_undo_action(&db, &action, false).unwrap();
        let inside = db.query_rows("SELECT collection_key, item_key FROM collection_items", &[]).unwrap();
        assert_eq!(inside.len(), 1);
        assert_eq!((inside[0].get_str("collection_key"), inside[0].get_str("item_key")), (Some(coll.as_str()), Some(kb.as_str())));
        assert_eq!(count(&db, "SELECT count(*) AS n FROM items WHERE deleted = 0 AND item_type = 'journalArticle'"), 1);
    }

    #[test]
    fn an_undo_of_several_steps_that_fails_changes_nothing() {
        let db = RusqliteBackend::open_library(":memory:").unwrap();
        let (action, ..) = deleted_with_its_papers(&db);
        // The papers are restored after the collection, and that fails.
        db.execute_batch("CREATE TRIGGER no_restore BEFORE UPDATE OF deleted ON items BEGIN SELECT RAISE(ABORT, 'no'); END").unwrap();
        assert!(apply_undo_action(&db, &action, false).is_err());
        assert_eq!(count(&db, "SELECT count(*) AS n FROM collections"), 0);
        db.execute_batch("DROP TRIGGER no_restore").unwrap();
        apply_undo_action(&db, &action, false).unwrap();
        assert_eq!(count(&db, "SELECT count(*) AS n FROM collection_items"), 2);
    }

    #[test]
    fn a_change_made_during_a_redo_in_the_background_stays_the_last_one() {
        let step = || UndoAction::CannotUndo { item_keys: Vec::new() };
        let mut stack = UndoStack::with_capacity(3);
        stack.push("Old", step());
        stack.push("Newer", step());
        stack.restore_undo_below(UndoEntry { label: "Renamed".into(), action: step() }, 1);
        assert_eq!(stack.undo_entries.iter().map(|e| e.label.as_str()).collect::<Vec<_>>(), ["Old", "Renamed", "Newer"]);
    }

    #[test]
    fn stack_bounds_at_max_entries_and_clears_redo_on_push() {
        let mut stack = UndoStack::with_capacity(3);
        for i in 0..5 {
            stack.push(
                format!("Edit {i}"),
                UndoAction::PluginCustom {
                    plugin_id: "test".into(),
                    undo_payload: format!("u{i}"),
                    redo_payload: format!("r{i}"),
                },
            );
        }
        assert_eq!(stack.undo_len(), 3);
        assert_eq!(stack.undo_label(), Some("Edit 4"));

        let popped = stack.take_undo().unwrap();
        assert_eq!(popped.label, "Edit 4");
        stack.push_redo(popped);
        assert_eq!(stack.redo_label(), Some("Edit 4"));
        assert_eq!(stack.undo_label(), Some("Edit 3"));

        // New push clears redo branch.
        stack.push(
            "Edit New",
            UndoAction::PluginCustom {
                plugin_id: "test".into(),
                undo_payload: "uN".into(),
                redo_payload: "rN".into(),
            },
        );
        assert!(!stack.can_redo());
        assert_eq!(stack.undo_len(), 3);
        assert_eq!(stack.undo_label(), Some("Edit New"));
    }

    #[test]
    fn apply_undo_and_redo_field_tag_collection_related_and_trash() {
        let db = RusqliteBackend::open_library(":memory:").unwrap();
        let ka = make_article(&db, "Original Title");
        let kb = make_article(&db, "Second Paper");
        let col = create_collection(
            &db,
            "Reading",
            None,
            Some(USER_LIBRARY),
            CreateCollectionOptions::default(),
        )
        .unwrap();

        // 1. Field edit undo/redo
        let mut patch = Map::new();
        patch.insert("title".into(), json!("Updated Title"));
        patch_item(&db, &ka, &patch).unwrap();
        let field_action = UndoAction::ItemFieldEdits {
            changes: vec![ItemFieldSnapshot {
                item_key: ka.clone(),
                field: "title".into(),
                before: Some(json!("Original Title")),
                after: Some(json!("Updated Title")),
            }],
        };
        apply_undo_action(&db, &field_action, false).unwrap();
        assert_eq!(
            get_item_detail(&db, &ka)
                .unwrap()
                .unwrap()
                .data
                .get("title")
                .and_then(Value::as_str),
            Some("Original Title")
        );
        apply_undo_action(&db, &field_action, true).unwrap();
        assert_eq!(
            get_item_detail(&db, &ka)
                .unwrap()
                .unwrap()
                .data
                .get("title")
                .and_then(Value::as_str),
            Some("Updated Title")
        );

        // 2. Collection membership undo/redo
        add_items_to_collection(&db, &col.key, std::slice::from_ref(&ka)).unwrap();
        let col_action = UndoAction::CollectionMembership {
            collection_key: col.key.clone(),
            item_keys: vec![ka.clone()],
            added: true,
        };
        apply_undo_action(&db, &col_action, false).unwrap();
        assert!(
            !get_item_detail(&db, &ka)
                .unwrap()
                .unwrap()
                .collections
                .contains(&col.key)
        );
        apply_undo_action(&db, &col_action, true).unwrap();
        assert!(
            get_item_detail(&db, &ka)
                .unwrap()
                .unwrap()
                .collections
                .contains(&col.key)
        );

        // 3. Tag membership undo/redo
        add_tags(&db, &ka, &["important".to_owned()]).unwrap();
        let tag_action = UndoAction::TagMembership {
            tag: "important".into(),
            item_keys: vec![ka.clone()],
            added: true,
        };
        apply_undo_action(&db, &tag_action, false).unwrap();
        assert!(get_item_detail(&db, &ka).unwrap().unwrap().tags.is_empty());
        apply_undo_action(&db, &tag_action, true).unwrap();
        assert_eq!(
            get_item_detail(&db, &ka).unwrap().unwrap().tags[0].tag,
            "important"
        );

        // 4. Related pairs undo/redo
        zn_db::db::items::add_related(&db, &ka, std::slice::from_ref(&kb)).unwrap();
        let rel_action = UndoAction::RelatedPairs {
            pairs: vec![(ka.clone(), kb.clone())],
            added: true,
        };
        apply_undo_action(&db, &rel_action, false).unwrap();
        assert!(
            get_item_detail(&db, &ka)
                .unwrap()
                .unwrap()
                .related
                .unwrap_or_default()
                .is_empty()
        );
        apply_undo_action(&db, &rel_action, true).unwrap();
        assert_eq!(
            get_item_detail(&db, &ka)
                .unwrap()
                .unwrap()
                .related
                .unwrap_or_default()
                .len(),
            1
        );

        // 5. Trash toggle undo/redo
        set_items_deleted(&db, std::slice::from_ref(&ka), true).unwrap();
        let trash_action = UndoAction::TrashToggle {
            item_keys: vec![ka.clone()],
            trashed: true,
        };
        apply_undo_action(&db, &trash_action, false).unwrap();
        assert!(
            !get_item_detail(&db, &ka)
                .unwrap()
                .unwrap()
                .data
                .get("deleted")
                .and_then(|v| v.as_bool().or_else(|| v.as_i64().map(|n| n != 0)))
                .unwrap_or(false)
        );
        apply_undo_action(&db, &trash_action, true).unwrap();
        assert!(
            get_item_detail(&db, &ka)
                .unwrap()
                .unwrap()
                .data
                .get("deleted")
                .and_then(|v| v.as_bool().or_else(|| v.as_i64().map(|n| n != 0)))
                .unwrap_or(false)
        );
    }
}
