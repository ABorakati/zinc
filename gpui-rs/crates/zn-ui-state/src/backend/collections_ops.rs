//! Collection CRUD, hierarchy management, visual styling, sections, and recent-collection MRU.

use super::*;

impl AppState {
    pub fn create_new_collection(
        &mut self,
        name: &str,
        parent_key: Option<&str>,
        cx: &mut Context<Self>,
    ) {
        if !self.guard_writable(cx) {
            return;
        }
        match create_collection(
            &*self.db,
            name,
            parent_key,
            Some(self.library_id),
            CreateCollectionOptions::default(),
        ) {
            Ok(col) => {
                self.services.acknowledge_db_self_write();
                if let Some(pk) = parent_key {
                    self.expanded_collections.insert(pk.to_owned());
                }
                self.reload_after_write(cx);
                self.toast(
                    format!("Created collection \"{}\"", col.name),
                    None,
                    ToastKind::Success,
                    cx,
                );
            }
            Err(e) => {
                self.toast(
                    "Could not create collection",
                    Some(e.to_string()),
                    ToastKind::Error,
                    cx,
                );
            }
        }
    }

    pub fn rename_collection(&mut self, key: &str, name: &str, cx: &mut Context<Self>) {
        if !self.guard_writable(cx) {
            return;
        }
        let patch = UpdateCollectionPatch {
            name: Some(name.to_owned()),
            parent_key: None,
        };
        match update_collection(&*self.db, key, patch) {
            Ok(_) => {
                self.services.acknowledge_db_self_write();
                self.reload_after_write(cx);
            }
            Err(e) => self.toast(
                "Could not rename collection",
                Some(e.to_string()),
                ToastKind::Error,
                cx,
            ),
        }
    }

    pub fn delete_collection(&mut self, key: &str, cx: &mut Context<Self>) {
        if !self.guard_writable(cx) {
            return;
        }
        // Snapshot the collection subtree (parent-before-child) and item memberships for Undo.
        let mut undo_snapshots = Vec::new();
        if let Ok(all_cols) = zn_db::db::collections::list_collections(&*self.db, self.library_id) {
            let mut queue = std::collections::VecDeque::new();
            queue.push_back(key.to_owned());
            let mut seen = HashSet::new();
            while let Some(cur_key) = queue.pop_front() {
                if !seen.insert(cur_key.clone()) {
                    continue;
                }
                if let Some(col) = all_cols.iter().find(|c| c.key == cur_key) {
                    let item_keys: Vec<String> = self
                        .db
                        .query_rows(
                            "SELECT item_key FROM collection_items WHERE collection_key = ? ORDER BY item_key",
                            &[zn_base::traits::SqlValue::Text(col.key.clone())],
                        )
                        .unwrap_or_default()
                        .into_iter()
                        .filter_map(|r| r.get_str("item_key").map(str::to_owned))
                        .collect();
                    undo_snapshots.push(crate::undo::DeletedCollectionSnapshot {
                        key: col.key.clone(),
                        name: col.name.clone(),
                        parent_key: col.parent_key.clone(),
                        library_id: self.library_id,
                        item_keys,
                    });
                    for child in all_cols
                        .iter()
                        .filter(|c| c.parent_key.as_deref() == Some(col.key.as_str()))
                    {
                        queue.push_back(child.key.clone());
                    }
                }
            }
        }
        if let Err(e) = delete_collection(&*self.db, key) {
            self.toast(
                "Could not delete collection",
                Some(e.to_string()),
                ToastKind::Error,
                cx,
            );
            return;
        }
        if let Some(root) = undo_snapshots.first() {
            let label = format!("Delete Collection \"{}\"", root.name);
            self.undo_stack.push(
                label,
                crate::undo::UndoAction::DeleteCollection {
                    collections: undo_snapshots,
                },
            );
        }
        self.services.acknowledge_db_self_write();
        self.collection_styles.forget(key);
        let _ = self.collection_styles.save_atomic();
        if self.view == LibraryView::Collection(key.to_owned()) {
            self.view = LibraryView::MyLibrary;
        }
        self.reload_after_write(cx);
        self.sync_services_selection();
        self.toast("Deleted collection", None, ToastKind::Success, cx);
    }

    pub fn delete_collection_and_items(&mut self, key: &str, cx: &mut Context<Self>) {
        if !self.guard_writable(cx) {
            return;
        }
        // Collect this collection and all its descendants.
        let mut target_cols = HashSet::new();
        target_cols.insert(key.to_owned());
        let mut changed = true;
        while changed {
            changed = false;
            for c in &self.collections {
                if let Some(ref pk) = c.parent_key {
                    if target_cols.contains(pk) && target_cols.insert(c.key.clone()) {
                        changed = true;
                    }
                }
            }
        }

        let mut item_keys = HashSet::new();
        for ck in &target_cols {
            let mut opts = ListOptions {
                library: Some(self.library_id),
                collection: Some(ck.clone()),
                ..Default::default()
            };
            let Some(keys) = list_every_key(&*self.db, &mut opts) else {
                self.toast(
                    "Could not delete collection",
                    Some("Its items could not be read, so nothing was changed.".to_owned()),
                    ToastKind::Error,
                    cx,
                );
                return;
            };
            item_keys.extend(keys);
        }

        let item_keys: Vec<String> = item_keys.into_iter().collect();
        let changes = match self.write_items_deleted(&item_keys, true) {
            Ok(changes) => changes,
            Err(e) => {
                self.toast(
                    "Could not delete collection",
                    Some(format!("Its items could not be moved to Trash: {e}")),
                    ToastKind::Error,
                    cx,
                );
                return;
            }
        };
        self.apply_deleted_changes_in_memory(&changes, true);

        if let Err(e) = delete_collection(&*self.db, key) {
            self.reload_after_write(cx);
            self.toast(
                "Could not delete collection",
                Some(format!("Its items are in Trash. {e}")),
                ToastKind::Error,
                cx,
            );
            return;
        }
        self.services.acknowledge_db_self_write();
        for ck in &target_cols {
            self.collection_styles.forget(ck);
        }
        let _ = self.collection_styles.save_atomic();
        if let LibraryView::Collection(cur) = &self.view {
            if target_cols.contains(cur) {
                self.view = LibraryView::MyLibrary;
            }
        }
        self.reload_after_write(cx);
        self.sync_services_selection();
        self.toast(
            "Deleted collection and items",
            Some(format!("Moved {} item(s) to Trash", changes.len())),
            ToastKind::Success,
            cx,
        );
    }

    pub fn reparent_collection(
        &mut self,
        key: &str,
        new_parent_key: Option<&str>,
        cx: &mut Context<Self>,
    ) {
        if !self.guard_writable(cx) {
            return;
        }
        let Some(col) = self.collections.iter().find(|c| c.key == key).cloned() else {
            return;
        };
        if col.parent_key.as_deref() == new_parent_key {
            return;
        }
        // Guard against self-parenting or cycles.
        if let Some(target_parent) = new_parent_key {
            if target_parent == key || self.is_descendant_collection(key, target_parent) {
                self.toast(
                    "Cannot move collection into itself",
                    None,
                    ToastKind::Error,
                    cx,
                );
                return;
            }
        }
        let patch = UpdateCollectionPatch {
            name: None,
            parent_key: Some(new_parent_key.map(str::to_owned)),
        };
        match update_collection(&*self.db, key, patch) {
            Ok(_) => {
                self.services.acknowledge_db_self_write();
                if let Some(pk) = new_parent_key {
                    self.expanded_collections.insert(pk.to_owned());
                }
                let target_label = new_parent_key.and_then(|pk| {
                    self.collections
                        .iter()
                        .find(|c| c.key == pk)
                        .map(|c| c.name.clone())
                });
                self.reload_after_write(cx);
                let msg = match target_label {
                    Some(pname) => format!("Moved \"{}\" into \"{pname}\"", col.name),
                    None => format!("Moved \"{}\" to top level", col.name),
                };
                self.toast(msg, None, ToastKind::Success, cx);
            }
            Err(e) => {
                self.toast(
                    "Could not move collection",
                    Some(e.to_string()),
                    ToastKind::Error,
                    cx,
                );
            }
        }
    }

    fn is_descendant_collection(&self, ancestor_key: &str, candidate_key: &str) -> bool {
        let mut cur = Some(candidate_key);
        for _ in 0..64 {
            let Some(k) = cur else { return false };
            if k == ancestor_key {
                return true;
            }
            cur = self
                .collections
                .iter()
                .find(|c| c.key == k)
                .and_then(|c| c.parent_key.as_deref());
        }
        false
    }

    pub fn toggle_pin_collection(&mut self, key: &str, cx: &mut Context<Self>) {
        let pinned = self.collection_styles.toggle_pin(key);
        let _ = self.collection_styles.save_atomic();
        let name = self
            .collections
            .iter()
            .find(|c| c.key == key)
            .map(|c| c.name.clone())
            .unwrap_or_else(|| "Collection".into());
        self.toast(
            if pinned {
                format!("Pinned \"{name}\"")
            } else {
                format!("Unpinned \"{name}\"")
            },
            None,
            ToastKind::Info,
            cx,
        );
    }

    pub fn set_collection_color(&mut self, key: &str, color: Option<&str>, cx: &mut Context<Self>) {
        self.collection_styles.set_color(key, color);
        let _ = self.collection_styles.save_atomic();
        let label = color.and_then(palette_name).unwrap_or("Default");
        self.toast(
            format!("Collection colour: {label}"),
            None,
            ToastKind::Info,
            cx,
        );
    }

    pub fn set_collection_icon(&mut self, key: &str, icon: Option<&str>, cx: &mut Context<Self>) {
        self.collection_styles.set_icon(key, icon);
        let _ = self.collection_styles.save_atomic();
        cx.notify();
    }

    pub fn set_collection_section(
        &mut self,
        key: &str,
        section: Option<&str>,
        cx: &mut Context<Self>,
    ) {
        self.collection_styles.set_section(key, section);
        let _ = self.collection_styles.save_atomic();
        if let Some(sec) = section {
            if self.collection_styles.group != CollectionGroupKey::Section {
                self.toast(
                    format!("Moved to section \"{sec}\""),
                    Some("Group collections \"By section\" to see it.".into()),
                    ToastKind::Info,
                    cx,
                );
                return;
            }
        }
        cx.notify();
    }

    pub fn create_collection_section(
        &mut self,
        name: &str,
        assign_collection_key: Option<&str>,
        cx: &mut Context<Self>,
    ) {
        let clean = name.trim();
        if clean.is_empty() {
            return;
        }
        self.collection_styles.add_section(clean);
        if let Some(k) = assign_collection_key {
            self.collection_styles.set_section(k, Some(clean));
        }
        self.collection_styles
            .set_group(CollectionGroupKey::Section);
        let _ = self.collection_styles.save_atomic();
        self.toast(
            format!("Created section \"{clean}\""),
            None,
            ToastKind::Success,
            cx,
        );
    }

    pub fn rename_collection_section(&mut self, from: &str, to: &str, cx: &mut Context<Self>) {
        let clean = to.trim();
        if clean.is_empty() || clean == from {
            return;
        }
        if self.collection_styles.rename_section(from, clean) {
            let _ = self.collection_styles.save_atomic();
            self.toast(
                format!("Renamed section to \"{clean}\""),
                None,
                ToastKind::Success,
                cx,
            );
        } else {
            self.toast(
                format!("A section named \"{clean}\" already exists"),
                None,
                ToastKind::Error,
                cx,
            );
        }
    }

    pub fn delete_collection_section(&mut self, name: &str, cx: &mut Context<Self>) {
        self.collection_styles.delete_section(name);
        let _ = self.collection_styles.save_atomic();
        self.toast(
            format!("Deleted section \"{name}\""),
            Some("Collections moved back to the default group.".into()),
            ToastKind::Info,
            cx,
        );
    }

    pub fn set_collection_sort(&mut self, sort: CollectionSortKey, cx: &mut Context<Self>) {
        self.collection_styles.set_sort(sort);
        let _ = self.collection_styles.save_atomic();
        cx.notify();
    }

    pub fn set_collection_group(&mut self, group: CollectionGroupKey, cx: &mut Context<Self>) {
        self.collection_styles.set_group(group);
        let _ = self.collection_styles.save_atomic();
        cx.notify();
    }

    pub fn toggle_collection_group_collapsed(&mut self, id: &str, cx: &mut Context<Self>) {
        self.collection_styles.toggle_collapsed(id);
        let _ = self.collection_styles.save_atomic();
        cx.notify();
    }

    /// Record a collection key as recently used (MRU at index 0, deduplicated, capped at 5).
    pub fn record_recent_collection(&mut self, key: &str) {
        let key = key.trim();
        if key.is_empty() {
            return;
        }
        self.recent_collection_keys.retain(|k| k != key);
        self.recent_collection_keys.insert(0, key.to_owned());
        self.recent_collection_keys
            .truncate(MAX_RECENT_COLLECTIONS);
    }

    /// Return up to 5 recently used collections that exist in the active library as
    /// `(key, "Parent / Child / Name")` full-path entries in most-recent-first order.
    pub fn recent_collections_with_paths(&self) -> Vec<(String, String)> {
        let by_key: HashMap<&str, &Collection> = self
            .collections
            .iter()
            .map(|c| (c.key.as_str(), c))
            .collect();
        let mut out = Vec::with_capacity(MAX_RECENT_COLLECTIONS);
        for key in &self.recent_collection_keys {
            if out.len() >= MAX_RECENT_COLLECTIONS {
                break;
            }
            let Some(col) = by_key.get(key.as_str()) else {
                continue;
            };
            let mut parts = vec![col.name.as_str()];
            let mut cursor = col.parent_key.as_deref();
            let mut visited = HashSet::new();
            visited.insert(col.key.as_str());
            while let Some(parent_key) = cursor {
                if !visited.insert(parent_key) {
                    break;
                }
                let Some(parent) = by_key.get(parent_key) else {
                    break;
                };
                parts.push(parent.name.as_str());
                cursor = parent.parent_key.as_deref();
            }
            parts.reverse();
            out.push((col.key.clone(), parts.join(" / ")));
        }
        out
    }
}
