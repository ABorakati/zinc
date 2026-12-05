//! The tag selector's "Display Automatic" switch: tags that only importers and translators added
//! (Zotero's tag type 1) are hidden while the switch is off. A tag with a colour always stays.

use std::collections::{HashMap, HashSet};

use zn_base::traits::SqlBackend;
use zn_db::db::tags::{TagCount, list_tags};

use super::AppState;

/// Every tag of the library with its use count, and the names of the tags whose every use is
/// automatic.
pub(super) fn list_tags_with_automatic(
    db: &dyn SqlBackend,
    library_id: i64,
) -> (Vec<TagCount>, HashSet<String>) {
    let tags = list_tags(db, library_id).unwrap_or_default();
    let auto_only = automatic_only_tags(db, library_id, &tags);
    (tags, auto_only)
}

/// The names in `tags` that are automatic on every item that has them. A failed lookup counts as
/// "no automatic tags", so no tag is hidden by mistake.
pub(super) fn automatic_only_tags(
    db: &dyn SqlBackend,
    library_id: i64,
    tags: &[TagCount],
) -> HashSet<String> {
    let automatic: HashMap<String, usize> = zn_ops::maintenance::automatic_tags(db, library_id)
        .unwrap_or_default()
        .into_iter()
        .map(|t| (t.tag, t.count))
        .collect();
    if automatic.is_empty() {
        return HashSet::new();
    }
    tags.iter()
        .filter(|t| automatic.get(&t.tag).is_some_and(|n| *n as i64 == t.count))
        .map(|t| t.tag.clone())
        .collect()
}

impl AppState {
    /// The tags the tag selector lists: all of them with "Display Automatic" on; with it off,
    /// every tag except the automatic-only ones that have no colour.
    pub fn visible_tags(&self) -> Vec<TagCount> {
        if self.show_auto_tags || self.auto_only_tags.is_empty() {
            return self.tags.clone();
        }
        self.tags
            .iter()
            .filter(|t| !self.auto_only_tags.contains(&t.tag) || self.tag_colors.contains_key(&t.tag))
            .cloned()
            .collect()
    }
}
