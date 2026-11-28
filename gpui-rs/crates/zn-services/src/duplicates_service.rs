//! Duplicate item detection, merge, and exclusion helpers wrapping `zn-ops::duplicates`.

use std::collections::BTreeMap;

use anyhow::Result;
use serde::{Deserialize, Serialize};
use zn_base::traits::SqlBackend;
use zn_ops::duplicates::{
    DetectOptions, DuplicateReason, ItemDetail, MergeDuplicatesInput, detect_duplicates,
    mark_not_duplicates, merge_duplicate_items,
};

/// UI-ready summary of a detected duplicate group.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DuplicateSetSummary {
    /// Deterministic group identifier derived from the sorted member keys.
    pub id: String,
    /// Item keys belonging to this duplicate set (ordered oldest-first).
    pub keys: Vec<String>,
    /// Representative title of the duplicate group.
    pub title: String,
    /// Match reason: `"doi"`, `"isbn"`, or `"title"`.
    pub reason: String,
    /// Representative creators summary (e.g. `"Smith et al."`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub creators_summary: Option<String>,
    /// Representative publication year, if known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub year: Option<i64>,
    /// Representative Zotero item type (e.g. `"journalArticle"`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub item_type: Option<String>,
}

fn reason_label(r: DuplicateReason) -> &'static str {
    match r {
        DuplicateReason::Doi => "doi",
        DuplicateReason::Isbn => "isbn",
        DuplicateReason::Title => "title",
    }
}

/// Detect duplicate item sets in the given library (`library_id: None` defaults to My Library).
pub fn detect_duplicate_sets(
    db: &dyn SqlBackend,
    library_id: Option<i64>,
) -> Result<Vec<DuplicateSetSummary>> {
    let list = detect_duplicates(
        db,
        DetectOptions {
            include_summary: true,
            library: library_id,
        },
    )
    .map_err(|e| anyhow::anyhow!("duplicate detection failed: {e}"))?;

    let mut out = Vec::with_capacity(list.sets.len());
    for set in list.sets {
        let mut sorted_keys = set.keys.clone();
        sorted_keys.sort();
        let id = sorted_keys.join(":");
        let title = set
            .title
            .filter(|t| !t.trim().is_empty())
            .unwrap_or_else(|| "(Untitled)".to_owned());
        out.push(DuplicateSetSummary {
            id,
            keys: set.keys,
            title,
            reason: reason_label(set.reason).to_owned(),
            creators_summary: set.creators_summary.filter(|s| !s.is_empty()),
            year: set.year.flatten(),
            item_type: set.item_type.filter(|s| !s.is_empty()),
        });
    }

    Ok(out)
}

/// Merge a set of duplicate items into `master_key` (or the oldest item when `None`).
pub fn merge_duplicate_set(
    db: &dyn SqlBackend,
    master_key: Option<String>,
    other_keys: Vec<String>,
    field_choices: BTreeMap<String, String>,
) -> Result<ItemDetail> {
    merge_duplicate_items(
        db,
        MergeDuplicatesInput {
            master_key,
            other_keys,
            field_choices,
        },
    )
    .map_err(|e| anyhow::anyhow!("duplicate merge failed: {e}"))
}

/// Record a set of items as not duplicates so future scans skip them.
pub fn mark_set_not_duplicates(db: &dyn SqlBackend, keys: &[String]) -> Result<()> {
    mark_not_duplicates(db, keys)
        .map_err(|e| anyhow::anyhow!("failed marking items as non-duplicates: {e}"))
}
