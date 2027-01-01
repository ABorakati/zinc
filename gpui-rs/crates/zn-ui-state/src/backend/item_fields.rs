//! Item pane edits that change more than one field of the item: which collections hold it, and the
//! library tags offered while a tag is being typed.

use std::borrow::Cow;

use gpui::Context;
use zn_base::traits::SqlValue;
use zn_db::db::collections::{add_items_to_collection, remove_items_from_collection};
use zn_db::db::items::{ListOptions, RelatedItem, list_items};
use zn_db::db::tags::TagCount;
use zn_search::search::fold::fold_search_text;

use crate::types::ToastKind;

use super::AppState;

/// Tags the item pane lists under the tag box while a tag is being typed.
pub const TAG_SUGGESTION_LIMIT: usize = 8;

/// Maximum number of metadata field or creator suggestions returned by default.
pub const METADATA_SUGGESTION_LIMIT: usize = 8;

/// A creator suggestion aggregated from existing items in the open library.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CreatorSuggestion {
    pub first_name: String,
    pub last_name: String,
    pub creator_type: String,
    pub count: i64,
}

/// A field-value suggestion aggregated from existing items in the open library.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FieldValueSuggestion {
    pub value: String,
    pub count: i64,
}

/// Item JSON fields allowlisted for metadata auto-suggest queries.
pub const AUTOSUGGEST_FIELDS: &[&str] = &[
    "publicationTitle",
    "journalAbbreviation",
    "publisher",
    "proceedingsTitle",
    "bookTitle",
    "series",
    "place",
    "university",
    "institution",
    "language",
];

/// Returns `true` if `field` is allowlisted for metadata auto-suggest queries.
pub fn is_autosuggest_field(field: &str) -> bool {
    AUTOSUGGEST_FIELDS.contains(&field)
}

/// Rank library field-value suggestions against `query` using accent- and case-insensitive
/// folding. Prefix matches sort first, then highest frequency, then folded value ascending.
pub fn rank_field_suggestions<'a>(
    values: impl IntoIterator<Item = &'a FieldValueSuggestion>,
    query: &str,
    limit: usize,
) -> Vec<FieldValueSuggestion> {
    let needle_raw = query.trim();
    if needle_raw.is_empty() || limit == 0 {
        return Vec::new();
    }
    let needle = fold_search_text(needle_raw);
    let mut hits: Vec<(bool, Cow<'a, str>, &'a FieldValueSuggestion)> = values
        .into_iter()
        .filter(|v| !v.value.trim().is_empty())
        .filter_map(|v| {
            let folded = fold_search_text(v.value.as_str());
            folded
                .as_ref()
                .contains(needle.as_ref())
                .then(|| (folded.as_ref().starts_with(needle.as_ref()), folded, v))
        })
        .collect();
    hits.sort_by(|(a_prefix, a_folded, a), (b_prefix, b_folded, b)| {
        b_prefix
            .cmp(a_prefix)
            .then_with(|| b.count.cmp(&a.count))
            .then_with(|| a_folded.cmp(b_folded))
    });
    hits.into_iter()
        .take(limit)
        .map(|(_, _, v)| v.clone())
        .collect()
}

/// Rank library creator suggestions against `last_query` and `first_query` using accent- and
/// case-insensitive folding. When `first_query` is empty, `last_query` also matches `"first last"`
/// and `"last, first"`. Sort order: last-name prefix, first-name prefix, count descending, folded
/// `(last_name, first_name)` ascending.
pub fn rank_creator_suggestions<'a>(
    creators: impl IntoIterator<Item = &'a CreatorSuggestion>,
    last_query: &str,
    first_query: &str,
    limit: usize,
) -> Vec<CreatorSuggestion> {
    let last_raw = last_query.trim();
    let first_raw = first_query.trim();
    if (last_raw.is_empty() && first_raw.is_empty()) || limit == 0 {
        return Vec::new();
    }
    let last_needle = fold_search_text(last_raw);
    let first_needle = fold_search_text(first_raw);
    let mut hits: Vec<(bool, bool, Cow<'a, str>, Cow<'a, str>, &'a CreatorSuggestion)> = creators
        .into_iter()
        .filter(|c| !c.last_name.trim().is_empty() || !c.first_name.trim().is_empty())
        .filter_map(|c| {
            let folded_last = fold_search_text(c.last_name.as_str());
            let folded_first = fold_search_text(c.first_name.as_str());
            let matches = match (last_needle.is_empty(), first_needle.is_empty()) {
                (false, true) => {
                    folded_last.as_ref().contains(last_needle.as_ref())
                        || format!("{folded_first} {folded_last}").contains(last_needle.as_ref())
                        || format!("{folded_last}, {folded_first}").contains(last_needle.as_ref())
                }
                (true, false) => folded_first.as_ref().contains(first_needle.as_ref()),
                (false, false) => {
                    folded_last.as_ref().contains(last_needle.as_ref())
                        && folded_first.as_ref().contains(first_needle.as_ref())
                }
                (true, true) => false,
            };
            if !matches {
                return None;
            }
            let last_prefix =
                !last_needle.is_empty() && folded_last.as_ref().starts_with(last_needle.as_ref());
            let first_prefix =
                !first_needle.is_empty() && folded_first.as_ref().starts_with(first_needle.as_ref());
            Some((last_prefix, first_prefix, folded_last, folded_first, c))
        })
        .collect();
    hits.sort_by(
        |(a_lp, a_fp, a_last, a_first, a), (b_lp, b_fp, b_last, b_first, b)| {
            b_lp.cmp(a_lp)
                .then_with(|| b_fp.cmp(a_fp))
                .then_with(|| b.count.cmp(&a.count))
                .then_with(|| a_last.cmp(b_last))
                .then_with(|| a_first.cmp(b_first))
        },
    );
    hits.into_iter()
        .take(limit)
        .map(|(_, _, _, _, c)| c.clone())
        .collect()
}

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
        if self.tags_loaded && self.list_load.tags_library_id == Some(self.library_id) {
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

    /// Suggest distinct values for an allowlisted metadata field in the open library.
    pub fn suggest_field_values(
        &self,
        field: &str,
        query: &str,
        limit: usize,
    ) -> Vec<FieldValueSuggestion> {
        if !is_autosuggest_field(field) || query.trim().is_empty() || limit == 0 {
            return Vec::new();
        }
        let sql = format!(
            "SELECT trim(CAST(json_extract(i.data, '$.{field}') AS TEXT)) AS val, count(*) AS count \
             FROM items i \
             WHERE i.deleted = 0 AND i.library_id = ? AND json_extract(i.data, '$.{field}') IS NOT NULL \
             GROUP BY val"
        );
        let rows = self
            .db
            .query_rows(&sql, &[SqlValue::Integer(self.library_id)])
            .unwrap_or_default();
        let found: Vec<FieldValueSuggestion> = rows
            .into_iter()
            .filter_map(|r| {
                let value = r.get_str("val")?.trim().to_owned();
                if value.is_empty() {
                    return None;
                }
                Some(FieldValueSuggestion {
                    value,
                    count: r.get_i64("count").unwrap_or(0),
                })
            })
            .collect();
        rank_field_suggestions(&found, query, limit)
    }

    /// Suggest creators from existing items in the open library matching `last_query` / `first_query`.
    pub fn suggest_creators(
        &self,
        last_query: &str,
        first_query: &str,
        limit: usize,
    ) -> Vec<CreatorSuggestion> {
        if (last_query.trim().is_empty() && first_query.trim().is_empty()) || limit == 0 {
            return Vec::new();
        }
        let rows = self
            .db
            .query_rows(
                "SELECT
                   trim(COALESCE(json_extract(c.value, '$.lastName'), json_extract(c.value, '$.name'), '')) AS last_name,
                   trim(COALESCE(json_extract(c.value, '$.firstName'), '')) AS first_name,
                   trim(COALESCE(json_extract(c.value, '$.creatorType'), 'author')) AS creator_type,
                   count(*) AS count
                 FROM items i, json_each(i.data, '$.creators') c
                 WHERE i.deleted = 0 AND i.library_id = ?
                 GROUP BY lower(last_name), lower(first_name)",
                &[SqlValue::Integer(self.library_id)],
            )
            .unwrap_or_default();
        let found: Vec<CreatorSuggestion> = rows
            .into_iter()
            .filter_map(|r| {
                let last_name = r.get_str("last_name").unwrap_or("").trim().to_owned();
                let first_name = r.get_str("first_name").unwrap_or("").trim().to_owned();
                if last_name.is_empty() && first_name.is_empty() {
                    return None;
                }
                let creator_type = r
                    .get_str("creator_type")
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .unwrap_or("author")
                    .to_owned();
                Some(CreatorSuggestion {
                    first_name,
                    last_name,
                    creator_type,
                    count: r.get_i64("count").unwrap_or(0),
                })
            })
            .collect();
        rank_creator_suggestions(&found, last_query, first_query, limit)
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
                self.undo_stack.push(
                    "Add 1 item(s) to collection",
                    crate::undo::UndoAction::CollectionMembership {
                        collection_key: collection_key.to_owned(),
                        item_keys: vec![item_key.to_owned()],
                        added: true,
                    },
                );
                self.after_collection_membership_change(item_key, cx);
                true
            }
            Err(e) => {
                self.toast(
                    zn_i18n::t(zn_i18n::MsgId::ToastAddToCollErr).to_string(),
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
                self.record_removal_from_collection(collection_key, vec![item_key.to_owned()]);
                self.after_collection_membership_change(item_key, cx);
                true
            }
            Err(e) => {
                self.toast(
                    zn_i18n::t(zn_i18n::MsgId::ToastRemoveFromCollErr).to_string(),
                    Some(e.to_string()),
                    ToastKind::Error,
                    cx,
                );
                false
            }
        }
    }

    /// Undo puts the items back into the collection.
    pub(super) fn record_removal_from_collection(&mut self, collection_key: &str, item_keys: Vec<String>) {
        if item_keys.is_empty() {
            return;
        }
        self.undo_stack.push(
            format!("Remove {} item(s) from collection", item_keys.len()),
            crate::undo::UndoAction::CollectionMembership {
                collection_key: collection_key.to_owned(),
                item_keys,
                added: false,
            },
        );
    }

    fn after_collection_membership_change(&mut self, item_key: &str, cx: &mut Context<Self>) {
        self.services.acknowledge_db_self_write();
        // Collection counts in the sidebar change as well as the open item.
        self.items_changed([item_key]);
        self.reload_changed(cx);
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

    fn field_val(value: &str, count: i64) -> FieldValueSuggestion {
        FieldValueSuggestion {
            value: value.to_owned(),
            count,
        }
    }

    fn creator(first: &str, last: &str, creator_type: &str, count: i64) -> CreatorSuggestion {
        CreatorSuggestion {
            first_name: first.to_owned(),
            last_name: last.to_owned(),
            creator_type: creator_type.to_owned(),
            count,
        }
    }

    #[test]
    fn field_suggestions_rank_prefix_then_frequency_and_fold_accents() {
        let values = vec![
            field_val("Journal of École", 50),
            field_val("école", 2),
            field_val("École Polytechnique", 10),
            field_val("ecole normale", 10),
            field_val("Nature", 100),
        ];
        let got: Vec<String> = rank_field_suggestions(&values, "ecole", 8)
            .into_iter()
            .map(|v| v.value)
            .collect();
        assert_eq!(
            got,
            vec![
                "ecole normale",
                "École Polytechnique",
                "école",
                "Journal of École",
            ]
        );
        assert!(rank_field_suggestions(&values, "   ", 8).is_empty());
        assert_eq!(rank_field_suggestions(&values, "ecole", 2).len(), 2);
        assert!(rank_field_suggestions(&values, "ecole", 0).is_empty());
    }

    #[test]
    fn creator_suggestions_fold_accents_filter_first_and_last_and_skip_empty() {
        let creators = vec![
            creator("Hans", "Müller", "author", 1),
            creator("Johann", "Müller", "author", 10),
            creator("Karl", "Müller", "editor", 25),
            creator("Anna", "Schmüller", "author", 30),
        ];

        // Empty query returns empty.
        assert!(rank_creator_suggestions(&creators, "", "", 8).is_empty());
        assert!(rank_creator_suggestions(&creators, "  ", "\t", 8).is_empty());

        // Accent-insensitive last-name query: prefix matches first, then count descending.
        let mull_raw = rank_creator_suggestions(&creators, "mull", "", 8);
        let mull: Vec<(&str, &str)> = mull_raw
            .iter()
            .map(|c| (c.first_name.as_str(), c.last_name.as_str()))
            .collect();
        assert_eq!(
            mull,
            vec![
                ("Karl", "Müller"),
                ("Johann", "Müller"),
                ("Hans", "Müller"),
                ("Anna", "Schmüller"),
            ]
        );

        // Combined last + first query filters out non-matching first names and puts first-name prefix first.
        let both_raw = rank_creator_suggestions(&creators, "mull", "ha", 8);
        let both: Vec<(&str, &str)> = both_raw
            .iter()
            .map(|c| (c.first_name.as_str(), c.last_name.as_str()))
            .collect();
        assert_eq!(both, vec![("Hans", "Müller"), ("Johann", "Müller")]);

        // When first_query is empty, last_query also matches "first last" and "last, first".
        let full = rank_creator_suggestions(&creators, "hans mull", "", 8);
        assert_eq!(full.len(), 1);
        assert_eq!(full[0].first_name, "Hans");
        assert_eq!(full[0].last_name, "Müller");

        let comma = rank_creator_suggestions(&creators, "muller, j", "", 8);
        assert_eq!(comma.len(), 1);
        assert_eq!(comma[0].first_name, "Johann");
    }

    #[test]
    fn autosuggest_field_allowlist_rejects_disallowed_and_injection_strings() {
        for allowed in AUTOSUGGEST_FIELDS {
            assert!(is_autosuggest_field(allowed), "expected {allowed} allowed");
        }
        assert!(!is_autosuggest_field("title"));
        assert!(!is_autosuggest_field("key"));
        assert!(!is_autosuggest_field("publicationTitle') OR 1=1 --"));
        assert!(!is_autosuggest_field(""));
    }
}
