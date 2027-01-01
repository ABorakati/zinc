//! Permanent deletion ("Empty Trash", "Delete Permanently") with the files the erased items
//! own, plus the confirmations that guard the destructive list actions
//! (`core/src/maintenance/erase.ts`, `files/cleanup.ts` and the dialogs in
//! `gpui-ui/src/features/maintenance/ops.ts`).
//!
//! The database work and the list of files to delete come from
//! `zn_ops::maintenance::erase_items_with_fs`. Only the app knows what it also needs:
//! the library's own `storage/<key>/` folder (an imported file there goes with its item)
//! and the Files & Storage settings (a *linked* file inside that folder goes too, when the
//! user turned "delete files with their items" on). A file outside the storage folder, or a
//! linked file the user keeps, is never touched.

use std::collections::HashSet;

use gpui::Context;
use zn_base::error::CoreResult;
use zn_base::traits::{SqlBackend, SqlValue};
use zn_ops::maintenance::{EraseReport, TagSnapshot, TrashCounts, erase_items_with_fs};

#[cfg(not(target_arch = "wasm32"))]
use zn_ops::maintenance::EraseStorageConfig;

use crate::AppState;
use crate::types::{ActiveDialog, LibraryView, ToastKind};

/// Rename a tag in this library, or merge it when the new name already exists. Every item
/// goes, including child notes, attachments and trashed items, and the tag's colour moves
/// with the name (the old app only reached 5000 top-level, non-trashed items).
pub(crate) fn rename_tag_in_app(
    st: &mut AppState,
    old: &str,
    new: &str,
    cx: &mut Context<AppState>,
) {
    let clean = new.trim();
    if clean.is_empty() || clean == old || !st.guard_writable(cx) {
        return;
    }
    let before = TagSnapshot::take(&*st.db, st.library_id, Some(&[old, clean]));
    let renamed = zn_ops::maintenance::rename_tag(&*st.db, old, clean, st.library_id);
    match renamed {
        Ok(report) => {
            let mut updated: Vec<String> = Vec::with_capacity(st.tag_filter.len());
            for t in &st.tag_filter {
                let next = if t == old {
                    clean.to_owned()
                } else {
                    t.clone()
                };
                if !updated.contains(&next) {
                    updated.push(next);
                }
            }
            st.tag_filter = updated;
            st.record_tag_change(format!("Rename tag \"{old}\" to \"{clean}\""), before);
            st.after_tag_change(cx);
            st.toast(
                if report.merged {
                    zn_i18n::tf(zn_i18n::MsgId::ToastMergedTagInto, &[("old", zn_i18n::Arg::Text(old)), ("new", zn_i18n::Arg::Text(clean))])
                } else {
                    zn_i18n::tf(zn_i18n::MsgId::ToastRenamedTagTo, &[("old", zn_i18n::Arg::Text(old)), ("new", zn_i18n::Arg::Text(clean))])
                },
                Some(zn_i18n::tf(zn_i18n::MsgId::ToastItemsUpdated, &[("items", zn_i18n::Arg::Text(&items_text(report.items)))])),
                ToastKind::Success,
                cx,
            );
        }
        Err(e) => st.toast(
            zn_i18n::t(zn_i18n::MsgId::ToastRenameTagErr).to_string(),
            Some(e.to_string()),
            ToastKind::Error,
            cx,
        ),
    }
}

/// Merge one tag into another (the old app asked for a target name and merged the same way).
pub(crate) fn merge_tag_in_app(
    st: &mut AppState,
    source: &str,
    target: &str,
    cx: &mut Context<AppState>,
) {
    let clean = target.trim();
    if clean.is_empty() || clean == source || !st.guard_writable(cx) {
        return;
    }
    let before = TagSnapshot::take(&*st.db, st.library_id, Some(&[source, clean]));
    let merged = zn_ops::maintenance::rename_tag(&*st.db, source, clean, st.library_id);
    match merged {
        Ok(report) => {
            let had_source = st.tag_filter.iter().any(|t| t == source);
            st.tag_filter.retain(|t| t != source);
            if had_source && !st.tag_filter.iter().any(|t| t == clean) {
                st.tag_filter.push(clean.to_owned());
            }
            st.record_tag_change(format!("Merge tag \"{source}\" into \"{clean}\""), before);
            st.after_tag_change(cx);
            st.toast(
                zn_i18n::tf(zn_i18n::MsgId::ToastMergedTagInto, &[("old", zn_i18n::Arg::Text(source)), ("new", zn_i18n::Arg::Text(clean))]),
                Some(zn_i18n::tf(zn_i18n::MsgId::ToastItemsUpdated, &[("items", zn_i18n::Arg::Text(&items_text(report.items)))])),
                ToastKind::Success,
                cx,
            );
        }
        Err(e) => st.toast(
            zn_i18n::t(zn_i18n::MsgId::ToastMergeTagsErr).to_string(),
            Some(e.to_string()),
            ToastKind::Error,
            cx,
        ),
    }
}

/// Delete a tag from every item in this library, with its colour, in one transaction.
pub(crate) fn delete_tag_in_app(st: &mut AppState, tag: &str, cx: &mut Context<AppState>) {
    if !st.guard_writable(cx) {
        return;
    }
    let before = TagSnapshot::take(&*st.db, st.library_id, Some(&[tag]));
    let deleted = zn_ops::maintenance::delete_tags(&*st.db, &[tag.to_owned()], st.library_id);
    match deleted {
        Ok(report) => {
            st.tag_filter.retain(|t| t != tag);
            st.record_tag_change(format!("Delete tag \"{tag}\""), before);
            st.after_tag_change(cx);
            st.toast(
                zn_i18n::tf(zn_i18n::MsgId::ToastDeletedTagNamed, &[("tag", zn_i18n::Arg::Text(tag))]),
                Some(zn_i18n::tf(zn_i18n::MsgId::ToastRemovedFromItems, &[("items", zn_i18n::Arg::Text(&items_text(report.items)))])),
                ToastKind::Success,
                cx,
            );
        }
        Err(e) => st.toast(
            zn_i18n::t(zn_i18n::MsgId::ToastDeleteTagErr).to_string(),
            Some(e.to_string()),
            ToastKind::Error,
            cx,
        ),
    }
}

/// "1 item" / "3 items", the way the old app wrote counts.
pub fn items_text(n: usize) -> String {
    if n == 1 {
        "1 item".to_owned()
    } else {
        format!("{n} items")
    }
}

/// The library's own `storage/` folder and the Files & Storage settings for one erase.
/// The settings are `None` when the config file has none (then only imported files go).
#[cfg(not(target_arch = "wasm32"))]
pub fn erase_storage(db_file: Option<&str>) -> (Option<String>, Option<EraseStorageConfig>) {
    use zn_db::files::storage::{
        effective_base_dir, own_storage_dir, read_config, zotero_base_pref,
    };

    let own = own_storage_dir(db_file);
    let cfg = read_config(db_file);
    let base = effective_base_dir(&cfg, zotero_base_pref(None).as_deref());
    let Some(storage) = cfg.storage.as_ref() else {
        return (own, None);
    };
    let erase = EraseStorageConfig {
        dir: storage.dir.clone(),
        delete_files: storage.delete_files.unwrap_or(false),
        prune_empty_dirs: storage.prune_empty_dirs.unwrap_or(true),
        base_dir: base,
    };
    (own, Some(erase))
}

/// Permanently delete `requested` with every child note, attachment and annotation, and
/// the files those items own. Keys that do not exist come back in the report's `missing`.
pub fn erase_items_with_storage(
    db: &dyn SqlBackend,
    requested: &[String],
    db_path: &str,
) -> CoreResult<EraseReport> {
    #[cfg(not(target_arch = "wasm32"))]
    {
        use zn_base::traits::FsBackend;

        let db_file = Some(db_path).filter(|p| !p.is_empty() && *p != ":memory:");
        let (own_dir, storage_cfg) = erase_storage(db_file);
        let fs = zn_db::files::storage::NativeFs;
        let fs_ref: &dyn FsBackend = &fs;
        erase_items_with_fs(
            db,
            Some(fs_ref),
            requested,
            own_dir.as_deref(),
            storage_cfg.as_ref(),
        )
    }
    #[cfg(target_arch = "wasm32")]
    {
        // The browser edition keeps its files in a virtual folder the core opens itself.
        let _ = db_path;
        erase_items_with_fs(db, None, requested, None, None)
    }
}

/// What the Trash holds, for the Empty Trash confirmation: top-level trashed items, and
/// everything they own (attachments, notes, annotations).
pub fn trash_counts_now(db: &dyn SqlBackend, library_id: i64) -> CoreResult<TrashCounts> {
    zn_ops::maintenance::trash_counts(db, None, library_id, zn_ops::maintenance::now_ms())
}

/// How many records "Delete Permanently" removes: the items the user picked plus every
/// child attachment, note and annotation that belongs to them.
pub fn descendants_count(db: &dyn SqlBackend, keys: &[String]) -> usize {
    zn_ops::maintenance::with_descendants(db, keys)
        .map(|all| all.len())
        .unwrap_or(keys.len())
}

/// A destructive list action waiting for the user to accept it.
#[derive(Debug, Clone)]
pub enum TrashConfirm {
    /// "Delete Permanently": the trashed items the user picked and everything they own.
    DeletePermanently {
        keys: Vec<String>,
        items: usize,
        total: usize,
    },
    /// Move several items to the Trash (the old app asked first when more than one).
    MoveToTrash(Vec<String>),
    /// Take items out of a collection; they stay in the library and in other collections.
    RemoveFromCollection {
        collection_key: String,
        name: String,
        keys: Vec<String>,
    },
    /// Delete every automatic tag in this library, keeping the manually added ones.
    DeleteAutomaticTags(usize),
}

impl TrashConfirm {
    pub fn title(&self) -> String {
        match self {
            Self::DeletePermanently { items, .. } => zn_i18n::tp(
                zn_i18n::MsgId::TrashConfirmDeletePermTitle,
                *items as i64,
                &[("count", zn_i18n::Arg::Int(*items as i64))],
            ),
            Self::MoveToTrash(keys) => zn_i18n::tp(
                zn_i18n::MsgId::TrashConfirmMoveTitle,
                keys.len() as i64,
                &[("count", zn_i18n::Arg::Int(keys.len() as i64))],
            ),
            Self::RemoveFromCollection { name, keys, .. } => zn_i18n::tp(
                zn_i18n::MsgId::TrashConfirmRemoveColTitle,
                keys.len() as i64,
                &[
                    ("count", zn_i18n::Arg::Int(keys.len() as i64)),
                    ("name", zn_i18n::Arg::Text(name)),
                ],
            ),
            Self::DeleteAutomaticTags(_) => {
                zn_i18n::t(zn_i18n::MsgId::TrashConfirmDeleteAutoTagsTitle).to_string()
            }
        }
    }

    pub fn body(&self) -> String {
        match self {
            Self::DeletePermanently { items, total, .. } => {
                let extra = total.saturating_sub(*items);
                if extra == 0 {
                    zn_i18n::tp(
                        zn_i18n::MsgId::TrashConfirmDeletePermBody,
                        *items as i64,
                        &[("count", zn_i18n::Arg::Int(*items as i64))],
                    )
                } else if *items == 1 {
                    zn_i18n::tp(
                        zn_i18n::MsgId::TrashConfirmDeletePermBodyOneWithChildren,
                        extra as i64,
                        &[("extra", zn_i18n::Arg::Int(extra as i64))],
                    )
                } else {
                    zn_i18n::tp(
                        zn_i18n::MsgId::TrashConfirmDeletePermBodyManyWithChildren,
                        extra as i64,
                        &[
                            ("items", zn_i18n::Arg::Int(*items as i64)),
                            ("extra", zn_i18n::Arg::Int(extra as i64)),
                        ],
                    )
                }
            }
            Self::MoveToTrash(_) => zn_i18n::t(zn_i18n::MsgId::TrashConfirmMoveBody).to_string(),
            Self::RemoveFromCollection { .. } => {
                zn_i18n::t(zn_i18n::MsgId::TrashConfirmRemoveColBody).to_string()
            }
            Self::DeleteAutomaticTags(n) => zn_i18n::tp(
                zn_i18n::MsgId::TrashConfirmDeleteAutoTagsBody,
                *n as i64,
                &[("count", zn_i18n::Arg::Int(*n as i64))],
            ),
        }
    }

    pub fn confirm_label(&self) -> gpui::SharedString {
        let id = match self {
            Self::DeletePermanently { .. } => zn_i18n::MsgId::TrashConfirmDeletePermBtn,
            Self::MoveToTrash(_) => zn_i18n::MsgId::ItemMenuMoveToTrash,
            Self::RemoveFromCollection { .. } => zn_i18n::MsgId::SecurityRemove,
            Self::DeleteAutomaticTags(_) => zn_i18n::MsgId::TrashConfirmDeleteAutoTagsBtn,
        };
        zn_ui_theme::tr(id)
    }

    /// Deleting is irreversible; moving to the Trash and taking items out of a collection are not.
    pub fn danger(&self) -> bool {
        matches!(
            self,
            Self::DeletePermanently { .. } | Self::DeleteAutomaticTags(_)
        )
    }

    /// Stable identity for the dialog card, so the same prompt keeps its state.
    pub fn identity(&self) -> String {
        match self {
            Self::DeletePermanently { total, .. } => format!("delete-permanently:{total}"),
            Self::MoveToTrash(keys) => format!("move-to-trash:{}", keys.len()),
            Self::RemoveFromCollection {
                collection_key,
                keys,
                ..
            } => format!("remove-from-collection:{collection_key}:{}", keys.len()),
            Self::DeleteAutomaticTags(n) => format!("delete-auto-tags:{n}"),
        }
    }
}

impl crate::AppState {
    /// "Empty Trash": erase everything in the Trash, with the files its items own.
    pub fn empty_trash(&mut self, cx: &mut Context<Self>) {
        if !self.guard_writable(cx) {
            return;
        }
        let keys = zn_ops::maintenance::trashed_keys(
            &*self.db,
            None,
            self.library_id,
            zn_ops::maintenance::now_ms(),
        );
        let erased =
            keys.and_then(|keys| erase_items_with_storage(&*self.db, &keys, &self.db_path));
        match erased {
            Ok(report) => self.after_erase(None, &report, cx),
            Err(e) => self.toast(
                zn_i18n::t(zn_i18n::MsgId::ToastEmptyTrashErr).to_string(),
                Some(e.to_string()),
                ToastKind::Error,
                cx,
            ),
        }
    }

    /// "Delete Permanently": ask first, counting everything that goes with the items.
    pub fn confirm_delete_permanently(&mut self, keys: &[String], cx: &mut Context<Self>) {
        if keys.is_empty() || !self.guard_writable(cx) {
            return;
        }
        let trashed = self.in_trash(keys);
        if trashed.is_empty() {
            self.confirm_move_to_trash(keys.to_vec(), cx);
            return;
        }
        let keys = &trashed[..];
        let items = keys.len();
        let total = descendants_count(&*self.db, keys).max(items);
        self.open_dialog = Some(ActiveDialog::TrashConfirm(
            TrashConfirm::DeletePermanently {
                keys: keys.to_vec(),
                items,
                total,
            },
        ));
        cx.notify();
    }

    /// Move several selected items to the Trash, asking first when more than one is picked.
    pub fn confirm_move_to_trash(&mut self, keys: Vec<String>, cx: &mut Context<Self>) {
        if keys.is_empty() {
            return;
        }
        if keys.len() == 1 {
            self.set_items_deleted(&keys, true, cx);
            return;
        }
        self.open_dialog = Some(ActiveDialog::TrashConfirm(TrashConfirm::MoveToTrash(keys)));
        cx.notify();
    }

    /// "Remove Item from Collection": ask first, then take the items out of the collection.
    pub fn confirm_remove_items_from_collection(
        &mut self,
        collection_key: &str,
        keys: &[String],
        cx: &mut Context<Self>,
    ) {
        if keys.is_empty() || !self.guard_writable(cx) {
            return;
        }
        let name = self
            .collections
            .iter()
            .find(|c| c.key == collection_key)
            .map(|c| c.name.clone())
            .filter(|n| !n.trim().is_empty())
            .unwrap_or_else(|| "this collection".to_owned());
        self.open_dialog = Some(ActiveDialog::TrashConfirm(
            TrashConfirm::RemoveFromCollection {
                collection_key: collection_key.to_owned(),
                name,
                keys: keys.to_vec(),
            },
        ));
        cx.notify();
    }

    /// "Delete Automatic Tags in This Library": ask first, counting the automatic tags.
    pub fn confirm_delete_automatic_tags(&mut self, cx: &mut Context<Self>) {
        if !self.guard_writable(cx) {
            return;
        }
        let count = zn_ops::maintenance::automatic_tags(&*self.db, self.library_id)
            .map(|tags| tags.len())
            .unwrap_or(0);
        if count == 0 {
            self.toast(
                zn_i18n::t(zn_i18n::MsgId::ToastNoAutoTags).to_string(),
                None,
                ToastKind::Info,
                cx,
            );
            return;
        }
        self.open_dialog = Some(ActiveDialog::TrashConfirm(
            TrashConfirm::DeleteAutomaticTags(count),
        ));
        cx.notify();
    }

    /// Run the action the user just accepted.
    pub fn confirm_trash_action(&mut self, action: &TrashConfirm, cx: &mut Context<Self>) {
        match action {
            TrashConfirm::DeletePermanently { keys, .. } => self.delete_permanently(keys, cx),
            TrashConfirm::MoveToTrash(keys) => self.set_items_deleted(keys, true, cx),
            TrashConfirm::RemoveFromCollection {
                collection_key,
                keys,
                ..
            } => self.remove_items_from_collection(collection_key, keys, cx),
            TrashConfirm::DeleteAutomaticTags(_) => self.delete_automatic_tags(cx),
        }
    }

    /// Those of `keys` that are in the Trash, or belong to an item that is. Nothing else may be erased.
    fn in_trash(&self, keys: &[String]) -> Vec<String> {
        let sql = "SELECT i.key FROM json_each(?) j CROSS JOIN items i ON i.key = j.value
                   LEFT JOIN items p ON p.key = i.parent_key WHERE i.deleted = 1 OR p.deleted = 1";
        let asked = serde_json::to_string(keys).unwrap_or_default();
        let rows = self.db.query_rows(sql, &[SqlValue::Text(asked)]).unwrap_or_default();
        rows.iter().filter_map(|row| row.get_str("key").map(str::to_owned)).collect()
    }

    /// Delete trashed items for good, with the files they own (already confirmed).
    pub fn delete_permanently(&mut self, keys: &[String], cx: &mut Context<Self>) {
        let keys = &self.in_trash(keys)[..];
        if keys.is_empty() || !self.guard_writable(cx) {
            return;
        }
        let erased = erase_items_with_storage(&*self.db, keys, &self.db_path);
        match erased {
            Ok(report) => self.after_erase(Some(keys), &report, cx),
            Err(e) => self.toast(
                zn_i18n::t(zn_i18n::MsgId::ToastDeletePermanentlyErr).to_string(),
                Some(e.to_string()),
                ToastKind::Error,
                cx,
            ),
        }
    }

    /// Take items out of a collection; they stay in the library and in their other collections.
    pub fn remove_items_from_collection(
        &mut self,
        collection_key: &str,
        keys: &[String],
        cx: &mut Context<Self>,
    ) {
        if keys.is_empty() || !self.guard_writable(cx) {
            return;
        }
        // The list of a collection can also show items that are only in its subcollections.
        let members: Vec<String> = keys
            .iter()
            .filter(|key| {
                self.db
                    .query_rows(
                        "SELECT 1 FROM collection_items WHERE collection_key = ? AND item_key = ?",
                        &[SqlValue::Text(collection_key.to_owned()), SqlValue::Text((*key).clone())],
                    )
                    .is_ok_and(|rows| !rows.is_empty())
            })
            .cloned()
            .collect();
        let removed =
            zn_db::db::collections::remove_items_from_collection(&*self.db, collection_key, keys);
        match removed {
            Ok(()) => {
                self.record_removal_from_collection(collection_key, members);
                self.clear_selection_after_delete(cx);
                self.select_next_after_removal(keys, cx);
                self.toast(
                    zn_i18n::tf(zn_i18n::MsgId::ToastRemovedFromCollection, &[("items", zn_i18n::Arg::Text(&items_text(keys.len())))]),
                    None,
                    ToastKind::Success,
                    cx,
                );
            }
            Err(e) => self.toast(
                zn_i18n::t(zn_i18n::MsgId::ToastRemoveFromCollErr).to_string(),
                Some(e.to_string()),
                ToastKind::Error,
                cx,
            ),
        }
    }

    /// Delete every automatic tag in this library; manually added tags stay.
    pub fn delete_automatic_tags(&mut self, cx: &mut Context<Self>) {
        if !self.guard_writable(cx) {
            return;
        }
        let before = TagSnapshot::take(&*self.db, self.library_id, None);
        let deleted = zn_ops::maintenance::delete_automatic_tags(&*self.db, self.library_id);
        match deleted {
            Ok(report) => {
                self.record_tag_change(zn_i18n::t(zn_i18n::MsgId::TrashConfirmDeleteAutoTagsBtn).to_string(), before);
                self.after_tag_change(cx);
                let gone = if report.tags == 1 {
                    "1 automatic tag".to_owned()
                } else {
                    format!("{} automatic tags", report.tags)
                };
                self.toast(
                    zn_i18n::tf(zn_i18n::MsgId::ToastDeletedNamed, &[("what", zn_i18n::Arg::Text(&gone))]),
                    Some(zn_i18n::tf(zn_i18n::MsgId::ToastItemsUpdated, &[("items", zn_i18n::Arg::Text(&items_text(report.items)))])),
                    ToastKind::Success,
                    cx,
                );
            }
            Err(e) => self.toast(
                zn_i18n::t(zn_i18n::MsgId::ToastDeleteAutoTagsErr).to_string(),
                Some(e.to_string()),
                ToastKind::Error,
                cx,
            ),
        }
    }

    /// After the Delete key removed `removed`, selects the item that the list chose before.
    pub(crate) fn select_next_after_removal(&mut self, removed: &[String], cx: &mut Context<Self>) {
        let Some((keys, next)) = self.extra.next_after_removal.take() else {
            return;
        };
        if keys != removed {
            return;
        }
        let at = if self.is_semantic_results_mode() {
            self.hybrid_search_hits.iter().position(|hit| hit.key == next)
        } else if self.fulltext_results_shown() {
            self.fulltext_hits.iter().position(|hit| hit.key == next)
        } else {
            self.items.iter().position(|item| item.key == next)
        };
        if let Some(at) = at {
            self.select_item(next, at, false, false, cx);
        }
    }

    /// The list and the item pane after items are gone for good: nothing is selected.
    fn clear_selection_after_delete(&mut self, cx: &mut Context<Self>) {
        self.selected_keys.clear();
        self.primary_selected = None;
        self.services.acknowledge_db_self_write();
        self.reload_after_write(cx);
        self.sync_services_selection();
    }

    /// After a tag change: reload the tags, colours and items, and the open item.
    pub(crate) fn after_tag_change(&mut self, cx: &mut Context<Self>) {
        self.services.acknowledge_db_self_write();
        self.reload_after_write(cx);
    }

    /// Report an erase: how many items and files went, warning about the files kept.
    /// `erased_keys` is `None` for Empty Trash (all trashed items) and `Some(keys)` for
    /// Delete Permanently. Because trashed items already have `deleted = 1`, erasing them
    /// never changes active collection/tag/duplicate counts, so we update UI state in-memory
    /// without a synchronous full-library reload.
    fn after_erase(
        &mut self,
        erased_keys: Option<&[String]>,
        report: &EraseReport,
        cx: &mut Context<Self>,
    ) {
        self.selected_keys.clear();
        self.primary_selected = None;
        self.selected_detail = None;
        self.editing_note_key = None;
        self.services.acknowledge_db_self_write();
        self.record_cannot_undo(
            if erased_keys.is_some() { zn_i18n::MsgId::TrashConfirmDeletePermBtn } else { zn_i18n::MsgId::DialogEmptyTrashConfirm },
            &[],
        );
        self.sync_services_selection();

        let mut needs_async_reload = false;
        match erased_keys {
            None => {
                if self.view == LibraryView::Trash {
                    self.items.clear();
                    self.total_items = 0;
                    self.groups.clear();
                    self.expanded_items.clear();
                    self.item_children.clear();
                    self.fulltext_hits.clear();
                    self.fulltext_total = 0;
                }
            }
            Some(keys) => {
                let key_set: HashSet<&str> = keys.iter().map(String::as_str).collect();
                let before = self.items.len();
                self.items.retain(|it| !key_set.contains(it.key.as_str()));
                let removed = before.saturating_sub(self.items.len()) as i64;
                if removed > 0 {
                    self.total_items = (self.total_items - removed).max(0);
                }
                for &k in &key_set {
                    self.expanded_items.remove(k);
                    self.item_children.remove(k);
                }
                for children in self.item_children.values_mut() {
                    let before = children.len();
                    children.retain(|c| !key_set.contains(c.key.as_str()));
                    if children.len() < before {
                        // The row of the item shows the number of its attachments and opens its main file.
                        needs_async_reload = true;
                    }
                }
                if !self.fulltext_hits.is_empty() {
                    let before_ft = self.fulltext_hits.len();
                    self.fulltext_hits
                        .retain(|h| !key_set.contains(h.key.as_str()));
                    let removed_ft = before_ft.saturating_sub(self.fulltext_hits.len()) as i64;
                    if removed_ft > 0 {
                        self.fulltext_total = (self.fulltext_total - removed_ft).max(0);
                    }
                }
                if !self.groups.is_empty() && removed > 0 {
                    if (self.items.len() as i64) >= self.total_items {
                        self.groups.clear(); // the list groups the loaded items itself
                    } else {
                        needs_async_reload = true;
                    }
                }
                if self.view != LibraryView::Trash {
                    // Programmatic permanent erase outside Trash may have touched live counts.
                    needs_async_reload = true;
                }
            }
        }
        if needs_async_reload {
            self.reload_all_async(cx);
        }
        if let Some(keys) = erased_keys {
            self.select_next_after_removal(keys, cx);
        }

        let mut parts: Vec<String> = Vec::new();
        if report.files_removed > 0 {
            parts.push(if report.files_removed == 1 {
                "1 stored file removed".to_owned()
            } else {
                format!("{} stored files removed", report.files_removed)
            });
        }
        if let Some(n) = report.linked_files_removed.filter(|n| *n > 0) {
            parts.push(if n == 1 {
                "1 file removed from the storage folder".to_owned()
            } else {
                format!("{n} files removed from the storage folder")
            });
        }
        self.toast(
            zn_i18n::tf(zn_i18n::MsgId::ToastPermanentlyDeleted, &[("items", zn_i18n::Arg::Text(&items_text(report.erased)))]),
            if parts.is_empty() {
                None
            } else {
                Some(parts.join(", "))
            },
            ToastKind::Success,
            cx,
        );
    }
}
