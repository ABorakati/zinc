//! The rows of the list. Both views draw these, and the keyboard, Select All and Delete go by them.

use std::collections::{HashMap, HashSet};

use zn_ui_state::attachment_kind::{in_order, main_file_to_label};
use zn_ui_state::{AppState, ChildOrder, ChildSummary, GroupBy, ItemSummary};

use crate::groups::{DisplayGroup, compute_groups};

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum ListRow {
    GroupHeader {
        label: String,
        count: i64,
        group_key: String,
        collapsed: bool,
    },
    Item {
        item_index: usize,
        expanded: bool,
    },
    Child {
        parent_index: usize,
        parent_key: String,
        child: ChildSummary,
        child_index: usize,
        is_last: bool,
        is_main: bool,
    },
}

/// Which items a New Tab page lists. The library lists all of them.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) enum Scope {
    #[default]
    All,
    Files,
    Notes,
}

impl Scope {
    pub(crate) fn matches(self, item: &ItemSummary) -> bool {
        match self {
            Self::All => true,
            Self::Files => {
                item.primary_attachment.is_some() || item.attachment_count > 0 || item.item_type == "attachment"
            }
            Self::Notes => item.item_type == "note" || item.note_count > 0,
        }
    }
}

/// The rows on screen and above and below it, from the first to the last. The results of a full-text or semantic
/// search are all there, whatever the scope.
pub(crate) fn build_rows(st: &AppState, scope: Scope) -> Vec<ListRow> {
    if st.ranked_results_shown() {
        return (0..st.items.len()).map(|item_index| ListRow::Item { item_index, expanded: false }).collect();
    }
    build_rows_from(
        &st.items,
        st.group_by,
        &compute_groups(st),
        &st.collapsed_groups,
        &st.expanded_items,
        &st.item_children,
        st.child_order,
        scope,
    )
}

/// The items of these rows, as places in `st.items`.
pub(crate) fn shown_items(st: &AppState, scope: Scope) -> Vec<usize> {
    let item = |row| if let ListRow::Item { item_index, .. } = row { Some(item_index) } else { None };
    build_rows(st, scope).into_iter().filter_map(item).collect()
}

/// Pure flattening helper for grouping, collapsed groups, and expanded child attachment/note rows.
pub(crate) fn build_rows_from(
    items: &[ItemSummary],
    group_by: GroupBy,
    groups: &[DisplayGroup],
    collapsed_groups: &HashSet<String>,
    expanded_items: &HashSet<String>,
    item_children: &HashMap<String, Vec<ChildSummary>>,
    child_order: ChildOrder,
    scope: Scope,
) -> Vec<ListRow> {
    let in_scope = |idx: usize| items.get(idx).is_some_and(|item| scope.matches(item));
    let mut rows = Vec::with_capacity(items.len());
    if group_by != GroupBy::None {
        for group in groups {
            let mut count = group.count;
            if scope != Scope::All {
                count = group.item_indices.iter().filter(|&&idx| in_scope(idx)).count() as i64;
                if count == 0 {
                    continue;
                }
            }
            let collapsed = collapsed_groups.contains(&group.key);
            rows.push(ListRow::GroupHeader {
                label: group.label.clone(),
                count,
                group_key: group.key.clone(),
                collapsed,
            });
            if !collapsed {
                for &idx in group.item_indices.iter().filter(|&&idx| in_scope(idx)) {
                    push_item(
                        items,
                        idx,
                        expanded_items,
                        item_children,
                        child_order,
                        &mut rows,
                    );
                }
            }
        }
    } else {
        for idx in (0..items.len()).filter(|&idx| in_scope(idx)) {
            push_item(items, idx, expanded_items, item_children, child_order, &mut rows);
        }
    }
    rows
}

fn push_item(
    items: &[ItemSummary],
    idx: usize,
    expanded_items: &HashSet<String>,
    item_children: &HashMap<String, Vec<ChildSummary>>,
    child_order: ChildOrder,
    rows: &mut Vec<ListRow>,
) {
    let Some(item) = items.get(idx) else {
        return;
    };
    let has_children = (item.attachment_count + item.note_count) > 0;
    let expanded = has_children && expanded_items.contains(&item.key);
    rows.push(ListRow::Item {
        item_index: idx,
        expanded,
    });
    if expanded {
        if let Some(children) = item_children.get(&item.key) {
            let count = children.len();
            let main = main_file_to_label(children);
            for (c_idx, child) in in_order(children, child_order).into_iter().enumerate() {
                rows.push(ListRow::Child {
                    parent_index: idx,
                    parent_key: item.key.clone(),
                    child: child.clone(),
                    child_index: c_idx,
                    is_last: c_idx + 1 == count,
                    is_main: main == Some(child.key.as_str()),
                });
            }
        }
    }
}
