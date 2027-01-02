//! Columns with a check box for one tag. The user chooses the tag and the title; the definitions are in the settings,
//! and the id of a column (`tag:<tag>`) goes into `visible_columns`, `card_fields` and the sort levels like any other.

use serde::{Deserialize, Serialize};
use zn_base::traits::SqlValue;

use super::*;

const PREFIX: &str = "tag:";

/// A tag that the user wants to see as a column.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct TagColumn {
    pub tag: String,
    pub title: String,
}

impl TagColumn {
    pub fn id(&self) -> String {
        format!("{PREFIX}{}", self.tag)
    }
}

/// The tag of a column id or sort key, if it is one of a tag column.
pub fn tag_of_column(id: &str) -> Option<&str> {
    id.strip_prefix(PREFIX)
}

/// The title that Zinc suggests for a tag: "To be read" for `/to-be-read`.
pub fn suggested_title(tag: &str) -> String {
    let words = tag.trim().trim_start_matches('/').replace(['-', '_'], " ");
    let mut letters = words.trim().chars();
    match letters.next() {
        Some(first) => first.to_uppercase().chain(letters).collect(),
        None => tag.trim().to_owned(),
    }
}

/// A sort key as the database knows it. The name of a tag can contain anything, also the signs that separate the sort
/// levels, so the database gets its bytes as hexadecimal digits.
pub(super) fn db_sort_key(key: &str) -> String {
    match tag_of_column(key) {
        Some(tag) => tag.bytes().fold("tag.".to_owned(), |key, byte| key + &format!("{byte:02x}")),
        None => key.to_owned(),
    }
}

pub fn has_tag(item: &ItemSummary, tag: &str) -> bool {
    item.tags.iter().flatten().any(|t| t.tag == tag)
}

impl AppState {
    /// The tag column with this id.
    pub fn tag_column(&self, id: &str) -> Option<&TagColumn> {
        let tag = tag_of_column(id)?;
        self.tag_columns.iter().find(|column| column.tag == tag)
    }

    /// Opens the dialog for a new tag column, or for the one of `tag`.
    pub fn open_tag_column_dialog(&mut self, tag: Option<String>, cx: &mut Context<Self>) {
        self.customise_open = false;
        self.ensure_tags_loaded_async();
        self.open_dialog = Some(ActiveDialog::TagColumn { tag });
        cx.notify();
    }

    /// Adds a column for `tag`, or changes the one of the tag `old`. A new one is shown at once in the current view.
    /// Without a title, it gets the suggested one.
    pub fn save_tag_column(&mut self, old: Option<&str>, tag: &str, title: &str, cx: &mut Context<Self>) {
        let (tag, title) = (tag.trim(), title.trim());
        if tag.is_empty() {
            return;
        }
        let title = if title.is_empty() { suggested_title(tag) } else { title.to_owned() };
        let column = TagColumn { tag: tag.to_owned(), title };
        match old {
            Some(old) => self.change_tag_of_column(old, tag),
            None => {
                // In the table it comes after the title: the last column can be outside the window.
                let (shown, place) = match self.view_mode {
                    ViewMode::Cards => (&mut self.card_fields, usize::MAX),
                    ViewMode::Table => (&mut self.visible_columns, 1),
                };
                if !shown.contains(&column.id()) {
                    shown.insert(place.min(shown.len()), column.id());
                }
            }
        }
        match self.tag_columns.iter_mut().find(|known| known.tag == tag) {
            Some(known) => *known = column,
            None => self.tag_columns.push(column),
        }
        self.tag_columns_changed(cx);
    }

    /// Removes the column. The papers keep the tag.
    pub fn remove_tag_column(&mut self, tag: &str, cx: &mut Context<Self>) {
        let id = format!("{PREFIX}{tag}");
        self.tag_columns.retain(|column| column.tag != tag);
        self.visible_columns.retain(|column| *column != id);
        self.card_fields.retain(|field| *field != id);
        self.column_widths.remove(&id);
        self.sort_levels.retain(|level| level.key != id);
        if self.sort_levels.is_empty() {
            self.sort_levels = PersistedPrefs::default().sort_levels;
        }
        self.results_sort = self.results_sort.take().filter(|level| level.key != id);
        self.tag_columns_changed(cx);
    }

    fn tag_columns_changed(&mut self, cx: &mut Context<Self>) {
        self.save_prefs_now();
        self.reload_items_async_or_sync(cx);
        cx.notify();
    }

    /// The tag `old` was renamed to `new` in one library. The columns are for all libraries, so the column stays as it
    /// is while papers of another library have `old`.
    pub(super) fn column_follows_tag(&mut self, old: &str, new: &str) {
        let used = self.db.query_rows("SELECT 1 FROM item_tags WHERE tag = ? LIMIT 1", &[SqlValue::Text(old.to_owned())]);
        if used.is_ok_and(|rows| rows.is_empty()) {
            self.change_tag_of_column(old, new);
            self.save_prefs_now();
        }
    }

    /// The column of the tag `old` is now that of `new`, at the same place. If `new` has a column already, that one
    /// stays. Does not save the settings.
    fn change_tag_of_column(&mut self, old: &str, new: &str) {
        if old == new || !self.tag_columns.iter().any(|column| column.tag == old) {
            return;
        }
        let (old_id, new_id) = (format!("{PREFIX}{old}"), format!("{PREFIX}{new}"));
        if self.tag_columns.iter().any(|column| column.tag == new) {
            self.tag_columns.retain(|column| column.tag != old);
        } else if let Some(column) = self.tag_columns.iter_mut().find(|column| column.tag == old) {
            column.tag = new.to_owned();
        }
        for ids in [&mut self.visible_columns, &mut self.card_fields] {
            if ids.contains(&new_id) {
                ids.retain(|id| *id != old_id);
            } else if let Some(id) = ids.iter_mut().find(|id| **id == old_id) {
                id.clone_from(&new_id);
            }
        }
        if let Some(width) = self.column_widths.remove(&old_id) {
            self.column_widths.entry(new_id.clone()).or_insert(width);
        }
        if self.sort_levels.iter().any(|level| level.key == new_id) {
            self.sort_levels.retain(|level| level.key != old_id);
        }
        for level in self.sort_levels.iter_mut().chain(&mut self.results_sort) {
            if level.key == old_id {
                level.key.clone_from(&new_id);
            }
        }
    }

    /// A click on the check box of `tag` in the row of the paper `key`: the paper gets the tag or loses it. If the
    /// paper is one of several selected ones, all of them become like it.
    pub fn toggle_tag_in_column(&mut self, key: &str, tag: &str, cx: &mut Context<Self>) {
        let Some(item) = self.items.iter().find(|item| item.key == key) else {
            return;
        };
        let add = !has_tag(item, tag);
        let keys = if self.selected_keys.len() > 1 && self.is_selected(key) {
            self.selected_keys.clone()
        } else {
            vec![key.to_owned()]
        };
        if add {
            self.add_tag_to_items(&keys, tag, cx);
        } else {
            self.take_tag_from_items(&keys, tag, cx);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_title_is_made_from_the_tag() {
        for (tag, title) in [
            ("/to-be-read", "To be read"),
            ("read_again", "Read again"),
            ("interesting", "Interesting"),
            ("für später", "Für später"),
            ("//read", "Read"),
            (" PhD thesis ", "PhD thesis"),
            ("/★★★★★", "★★★★★"),
            ("-", "-"),
            ("/", "/"),
        ] {
            assert_eq!(suggested_title(tag), title, "{tag}");
        }
    }

    #[test]
    fn the_database_gets_no_sign_of_the_tag() {
        assert_eq!(db_sort_key("year"), "year");
        assert_eq!(db_sort_key("tag:a:b,'c"), "tag.613a622c2763");
        assert_eq!(db_sort_key("tag:ü"), "tag.c3bc");
    }
}
