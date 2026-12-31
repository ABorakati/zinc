use std::collections::HashMap;

use gpui::{Hsla, rgb};
use serde_json::Value;
use zn_ui_state::{AppState, ChildSummary, GroupBy, ItemSummary};
use zn_ui_theme::{
    ThemeTokens, attachment_icon, is_web_snapshot_content_type, localized_item_type_label,
};

pub const STAR_TAG: &str = "Starred";

#[derive(Debug, Clone)]
pub struct DisplayGroup {
    pub key: String,
    pub label: String,
    pub count: i64,
    pub item_indices: Vec<usize>,
}

/// Partition `st.items` into display groups according to `st.group_by`.
/// Uses `st.groups` when its counts align with `st.items.len()`, otherwise derives groups
/// directly from `st.items` so every item is accounted for cleanly.
pub fn compute_groups(st: &AppState) -> Vec<DisplayGroup> {
    if st.group_by == GroupBy::None {
        return Vec::new();
    }

    let sum: i64 = st.groups.iter().map(|g| g.count).sum();
    // Aligned when the buckets cover exactly the loaded items, or while the rest of the view is
    // still loading in the background (buckets cover the full total; items are a sorted prefix).
    let aligned = sum as usize == st.items.len()
        || (sum == st.total_items && sum as usize > st.items.len());
    if !st.groups.is_empty() && aligned {
        let mut out = Vec::with_capacity(st.groups.len());
        let mut cursor = 0usize;
        for g in &st.groups {
            let count = g.count.max(0) as usize;
            let end = (cursor + count).min(st.items.len());
            let indices: Vec<usize> = (cursor..end).collect();
            let raw_key = g.value.as_deref().unwrap_or("__none__").to_owned();
            let label = group_label(st.group_by, g.value.as_deref());
            out.push(DisplayGroup {
                key: raw_key,
                label,
                count: g.count,
                item_indices: indices,
            });
            cursor = end;
        }
        return out;
    }

    // Fallback: group consecutive/matching items directly in Rust
    let mut order: Vec<String> = Vec::new();
    let mut buckets: HashMap<String, (Option<String>, Vec<usize>)> = HashMap::new();
    for (idx, item) in st.items.iter().enumerate() {
        let val = item_group_value(item, st.group_by);
        let key = val.as_deref().unwrap_or("__none__").to_owned();
        if let Some(entry) = buckets.get_mut(&key) {
            entry.1.push(idx);
        } else {
            order.push(key.clone());
            buckets.insert(key, (val, vec![idx]));
        }
    }

    order
        .into_iter()
        .filter_map(|key| {
            let (val, indices) = buckets.remove(&key)?;
            let count = indices.len() as i64;
            let label = group_label(st.group_by, val.as_deref());
            Some(DisplayGroup {
                key,
                label,
                count,
                item_indices: indices,
            })
        })
        .collect()
}

fn item_group_value(item: &ItemSummary, by: GroupBy) -> Option<String> {
    match by {
        GroupBy::None => None,
        GroupBy::Year => item.year.map(|y| y.to_string()),
        GroupBy::ItemType => Some(item.item_type.clone()),
        GroupBy::Publication => item.publication.clone().filter(|s| !s.trim().is_empty()),
        GroupBy::FirstAuthor => {
            if let Some(first) = item.creators.as_ref().and_then(|c| c.first()) {
                if !first.trim().is_empty() {
                    return Some(first.clone());
                }
            }
            let s = item.creators_summary.trim();
            if s.is_empty() {
                None
            } else {
                Some(s.to_owned())
            }
        }
        GroupBy::DateAdded => month_prefix(&item.date_added),
        GroupBy::DateModified => field_str(item, "dateModified").and_then(|s| month_prefix(&s)),
        GroupBy::HasPdf => {
            if let Some(ref pa) = item.primary_attachment {
                if pa.content_type.to_ascii_lowercase().contains("pdf") {
                    Some("0".into())
                } else {
                    Some("1".into())
                }
            } else if item.attachment_count > 0 {
                Some("1".into())
            } else {
                None
            }
        }
        GroupBy::Language => field_str(item, "language").filter(|s| !s.trim().is_empty()),
        GroupBy::Publisher => field_str(item, "publisher").filter(|s| !s.trim().is_empty()),
    }
}

fn month_prefix(iso: &str) -> Option<String> {
    // Count characters, not bytes: the text may hold non-ASCII characters.
    let prefix: String = iso.chars().take(7).collect();
    if prefix.chars().count() == 7 {
        Some(prefix)
    } else {
        None
    }
}

pub fn group_label(by: GroupBy, value: Option<&str>) -> String {
    use zn_i18n::MsgId;
    use zn_ui_theme::tr;
    let v = value.unwrap_or("").trim();
    if v.is_empty() {
        return match by {
            GroupBy::Year => tr(MsgId::ListGroupNoDate),
            GroupBy::Publication => tr(MsgId::ListGroupNoPublication),
            GroupBy::FirstAuthor => tr(MsgId::ListGroupNoAuthor),
            GroupBy::HasPdf => tr(MsgId::ListGroupNoFile),
            GroupBy::Language => tr(MsgId::ListGroupNoLanguage),
            GroupBy::Publisher => tr(MsgId::ListGroupNoPublisher),
            GroupBy::DateAdded | GroupBy::DateModified => tr(MsgId::ListGroupUnknown),
            _ => tr(MsgId::ListGroupOther),
        }
        .to_string();
    }

    match by {
        GroupBy::ItemType => localized_item_type_label(v).to_string(),
        GroupBy::DateAdded | GroupBy::DateModified => format_month_label(v),
        GroupBy::HasPdf => match v {
            "0" => tr(MsgId::GroupByHasPdf).to_string(),
            _ => tr(MsgId::ListGroupOtherFile).to_string(),
        },
        _ => v.to_owned(),
    }
}

fn format_month_label(v: &str) -> String {
    const MONTHS: [&str; 12] = [
        "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
    ];
    let mut parts = v.split('-');
    if let (Some(year), Some(month_str)) = (parts.next(), parts.next()) {
        if year.len() == 4 {
            if let Ok(m) = month_str.parse::<usize>() {
                if (1..=12).contains(&m) {
                    return format!("{} {}", MONTHS[m - 1], year);
                }
            }
        }
    }
    v.to_owned()
}

pub fn field_str(item: &ItemSummary, field: &str) -> Option<String> {
    let map = item.fields.as_ref()?;
    match map.get(field)? {
        Value::String(s) if !s.trim().is_empty() => Some(s.trim().to_owned()),
        Value::Number(n) => Some(n.to_string()),
        _ => None,
    }
}

pub fn is_regular(item: &ItemSummary) -> bool {
    !matches!(
        item.item_type.as_str(),
        "attachment" | "note" | "annotation"
    )
}

pub fn is_starred(item: &ItemSummary) -> bool {
    item.tags
        .as_ref()
        .map(|ts| ts.iter().any(|t| t.tag == STAR_TAG))
        .unwrap_or(false)
}

#[inline]
fn contains_ascii_ci(haystack: &str, needle: &str) -> bool {
    let h = haystack.as_bytes();
    let n = needle.as_bytes();
    if n.is_empty() {
        return true;
    }
    h.windows(n.len()).any(|w| w.eq_ignore_ascii_case(n))
}

pub fn open_label(content_type: &str) -> gpui::SharedString {
    use zn_i18n::MsgId;
    use zn_ui_theme::tr;
    if contains_ascii_ci(content_type, "epub") {
        tr(MsgId::ItemMenuOpenEpub)
    } else if is_web_snapshot_content_type(content_type) {
        tr(MsgId::ItemMenuOpenSnapshot)
    } else {
        tr(MsgId::ItemMenuOpenPdf)
    }
}

pub fn open_icon(content_type: &str) -> &'static str {
    if contains_ascii_ci(content_type, "epub") {
        "book-open"
    } else if is_web_snapshot_content_type(content_type) {
        "globe"
    } else {
        "file-text"
    }
}

pub fn needs_full_text(item: &ItemSummary) -> bool {
    is_regular(item) && item.primary_attachment.is_none() && item.item_type != "webpage"
}

pub fn webpage_of(item: &ItemSummary) -> Option<String> {
    if !is_regular(item) {
        return None;
    }
    if let Some(u) = field_str(item, "url") {
        let lower = u.to_ascii_lowercase();
        if lower.starts_with("http://") || lower.starts_with("https://") {
            return Some(u);
        }
    }
    if let Some(d) = field_str(item, "DOI") {
        let cleaned = d
            .trim()
            .trim_start_matches("https://doi.org/")
            .trim_start_matches("http://doi.org/")
            .trim_start_matches("https://dx.doi.org/")
            .trim_start_matches("http://dx.doi.org/")
            .trim_start_matches("doi:")
            .trim_start_matches("DOI:")
            .trim();
        if cleaned.starts_with("10.") && !cleaned.contains(char::is_whitespace) {
            return Some(format!("https://doi.org/{cleaned}"));
        }
    }
    None
}

pub fn extra_attachments(item: &ItemSummary) -> i64 {
    let primary = if item.primary_attachment.is_some() { 1 } else { 0 };
    (item.attachment_count - primary).max(0)
}

pub fn authors_text(item: &ItemSummary) -> String {
    if let Some(ref creators) = item.creators {
        if !creators.is_empty() {
            if creators.len() > 3 {
                return format!("{} et al.", creators[..3].join(", "));
            }
            return creators.join(", ");
        }
    }
    item.creators_summary.clone()
}

pub fn date10(s: &str) -> String {
    s.chars().take(10).collect()
}

/// Icon name and tint color for an expanded child row (matching `cards/ChildRow.tsx`).
pub fn child_look(child: &ChildSummary, theme: &ThemeTokens) -> (&'static str, Hsla) {
    if child.item_type == "note" {
        return ("sticky-note", rgb(0xD4A017).into());
    }
    let ct = child.content_type.as_deref().unwrap_or("");
    let ic = attachment_icon(child.content_type.as_deref(), child.link_mode.as_deref());
    let color = if child.link_mode.as_deref() == Some("linked_url")
        || is_web_snapshot_content_type(ct)
    {
        rgb(0x0EA5E9).into()
    } else if contains_ascii_ci(ct, "pdf") {
        rgb(0xEF4444).into()
    } else if contains_ascii_ci(ct, "epub") {
        rgb(0x10B981).into()
    } else if ct.len() >= 6 && ct.as_bytes()[..6].eq_ignore_ascii_case(b"image/") {
        rgb(0x8B5CF6).into()
    } else {
        theme.muted_foreground
    };
    (ic, color)
}

pub fn child_label(child: &ChildSummary) -> String {
    use zn_i18n::MsgId;
    use zn_ui_theme::tr;
    let t = child.title.trim();
    if !t.is_empty() {
        return t.to_owned();
    }
    if child.item_type == "note" {
        return tr(MsgId::ListUntitledNote).to_string();
    }
    let ct = child.content_type.as_deref().unwrap_or("");
    if contains_ascii_ci(ct, "pdf") {
        tr(MsgId::ListPdfAttachment).to_string()
    } else if contains_ascii_ci(ct, "epub") {
        tr(MsgId::ListEpubAttachment).to_string()
    } else if is_web_snapshot_content_type(ct) {
        tr(MsgId::ListSnapshot).to_string()
    } else {
        tr(MsgId::ListChildAttachment).to_string()
    }
}
