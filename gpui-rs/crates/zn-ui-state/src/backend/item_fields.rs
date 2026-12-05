//! Item pane edits that change more than one field of the item: which collections hold it, and the
//! library tags offered while a tag is being typed.

use gpui::Context;
use zn_base::traits::SqlValue;
use zn_db::db::collections::{add_items_to_collection, remove_items_from_collection};
use zn_db::db::items::{ListOptions, RelatedItem, list_items};
use zn_db::db::tags::TagCount;

use crate::types::ToastKind;

use super::AppState;

/// Tags the item pane lists under the tag box while a tag is being typed.
pub const TAG_SUGGESTION_LIMIT: usize = 8;

/// The tags among `tags` whose name contains `query` (any letter case), best first: names that
/// start with `query`, then the most used, then alphabetical. Tags in `exclude` (the ones the
/// item already has) are left out. At most `limit` are returned; none for an empty `query`.
pub fn rank_tag_suggestions<'a>(
    tags: impl IntoIterator<Item = &'a TagCount>,
    query: &str,
    exclude: &[String],
    limit: usize,
) -> Vec<TagCount> {
    let needle = query.trim().to_lowercase();
    if needle.is_empty() {
        return Vec::new();
    }
    let mut hits: Vec<(bool, String, &TagCount)> = tags
        .into_iter()
        .filter(|t| !exclude.iter().any(|e| e == &t.tag))
        .filter_map(|t| {
            let lower = t.tag.to_lowercase();
            lower
                .contains(&needle)
                .then(|| (lower.starts_with(&needle), lower, t))
        })
        .collect();
    hits.sort_by(|(a_prefix, a_lower, a), (b_prefix, b_lower, b)| {
        b_prefix
            .cmp(a_prefix)
            .then_with(|| b.count.cmp(&a.count))
            .then_with(|| a_lower.cmp(b_lower))
    });
    hits.into_iter()
        .take(limit)
        .map(|(_, _, t)| t.clone())
        .collect()
}

/// Escape `%`, `_` and `\` so `text` matches itself in a SQL `LIKE ... ESCAPE '\'` pattern.
fn escape_like(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        if matches!(c, '%' | '_' | '\\') {
            out.push('\\');
        }
        out.push(c);
    }
    out
}

impl AppState {
    /// Tags of the open library that match what the user typed (see [`rank_tag_suggestions`]).
    /// Uses the tag list the sidebar already holds; before that list is loaded it asks the
    /// library for just the matching tags, so typing never waits for the whole list.
    pub fn suggest_tags(&self, query: &str, exclude: &[String], limit: usize) -> Vec<TagCount> {
        if self.tags_loaded && self.tags_library_id == Some(self.library_id) {
            return rank_tag_suggestions(&self.tags, query, exclude, limit);
        }
        let needle = query.trim();
        if needle.is_empty() {
            return Vec::new();
        }
        let rows = self
            .db
            .query_rows(
                "SELECT t.tag, count(*) AS count FROM item_tags t JOIN items i ON i.key = t.item_key
                 WHERE i.deleted = 0 AND i.library_id = ? AND t.tag LIKE ? ESCAPE '\\' GROUP BY t.tag",
                &[
                    SqlValue::Integer(self.library_id),
                    SqlValue::Text(format!("%{}%", escape_like(needle))),
                ],
            )
            .unwrap_or_default();
        let found: Vec<TagCount> = rows
            .into_iter()
            .filter_map(|r| {
                Some(TagCount {
                    tag: r.get_str("tag")?.to_owned(),
                    count: r.get_i64("count").unwrap_or(0),
                })
            })
            .collect();
        rank_tag_suggestions(&found, query, exclude, limit)
    }

    /// Items of the open library that match what the user typed, for the "Add Related" picker.
    /// Searches the whole library, not only the list on screen. Items in the trash are not offered.
    pub fn search_library_items(&self, query: &str, limit: usize) -> Vec<RelatedItem> {
        let q = query.trim();
        if q.is_empty() {
            return Vec::new();
        }
        let opts = ListOptions {
            library: Some(self.library_id),
            q: Some(q.to_owned()),
            limit: Some(limit as i64),
            offset: Some(0),
            ..Default::default()
        };
        list_items(&*self.db, &opts)
            .map(|list| {
                list.items
                    .into_iter()
                    .map(|it| RelatedItem {
                        key: it.key,
                        item_type: it.item_type,
                        title: it.title,
                        creators_summary: it.creators_summary,
                        year: it.year,
                    })
                    .collect()
            })
            .unwrap_or_default()
    }

    /// Put an item into a collection (the item pane's "Add to collection"). The item stays
    /// selected. Returns whether it was added.
    pub fn add_item_to_collection(
        &mut self,
        item_key: &str,
        collection_key: &str,
        cx: &mut Context<Self>,
    ) -> bool {
        if !self.guard_writable(cx) {
            return false;
        }
        match add_items_to_collection(&*self.db, collection_key, &[item_key.to_owned()]) {
            Ok(()) => {
                self.after_collection_membership_change(cx);
                true
            }
            Err(e) => {
                self.toast(
                    "Could not add to the collection",
                    Some(e.to_string()),
                    ToastKind::Error,
                    cx,
                );
                false
            }
        }
    }

    /// Take an item out of one collection (the item pane's remove button). The item stays in the
    /// library and in its other collections, and stays selected. Returns whether it was removed.
    pub fn remove_item_from_collection(
        &mut self,
        item_key: &str,
        collection_key: &str,
        cx: &mut Context<Self>,
    ) -> bool {
        if !self.guard_writable(cx) {
            return false;
        }
        match remove_items_from_collection(&*self.db, collection_key, &[item_key.to_owned()]) {
            Ok(()) => {
                self.after_collection_membership_change(cx);
                true
            }
            Err(e) => {
                self.toast(
                    "Could not remove from the collection",
                    Some(e.to_string()),
                    ToastKind::Error,
                    cx,
                );
                false
            }
        }
    }

    fn after_collection_membership_change(&mut self, cx: &mut Context<Self>) {
        self.services.acknowledge_db_self_write();
        // Collection counts in the sidebar change as well as the open item.
        self.reload_all_sync();
        self.load_selected_detail_sync();
        cx.notify();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tag(name: &str, count: i64) -> TagCount {
        TagCount {
            tag: name.to_owned(),
            count,
        }
    }

    #[test]
    fn suggestions_put_prefix_matches_first_then_the_most_used() {
        let tags = vec![
            tag("deep learning", 2),
            tag("learning", 1),
            tag("Learning theory", 9),
            tag("machine learning", 40),
            tag("physics", 5),
        ];
        let got: Vec<String> = rank_tag_suggestions(&tags, "learn", &[], 8)
            .into_iter()
            .map(|t| t.tag)
            .collect();
        assert_eq!(
            got,
            vec![
                "Learning theory",
                "learning",
                "machine learning",
                "deep learning"
            ]
        );
    }

    #[test]
    fn suggestions_skip_tags_the_item_has_and_empty_queries() {
        let tags = vec![tag("alpha", 1), tag("alpine", 1), tag("beta", 1)];
        let have = vec!["alpha".to_owned()];
        let got = rank_tag_suggestions(&tags, " AL ", &have, 8);
        assert_eq!(got.len(), 1);
        assert_eq!(got[0].tag, "alpine");
        assert!(rank_tag_suggestions(&tags, "  ", &[], 8).is_empty());
        assert_eq!(rank_tag_suggestions(&tags, "a", &[], 2).len(), 2);
    }

    #[test]
    fn like_patterns_match_percent_and_underscore_literally() {
        assert_eq!(escape_like("50%_off\\"), "50\\%\\_off\\\\");
    }
}
