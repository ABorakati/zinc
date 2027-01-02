//! The Advanced Search / saved-search window: result levels, recursive nested boolean groups,
//! every Zotero and C3 condition field, valueless operators (`is empty` / `is not empty`), typed
//! value pickers (including annotation type/color swatches and storage types), quick-search
//! prefill, the four search options, live results and saving.
//!
//! The window keeps its own state (`AdvancedSearchState`) so the overlay host only creates it
//! and renders it. Results come from the compiled SQL engine (`saved_search_full`), not from
//! filtering the loaded page in memory.

#[cfg(not(target_arch = "wasm32"))]
use std::time::Duration;

#[cfg(not(target_arch = "wasm32"))]
use gpui::{AsyncApp, WeakEntity};
use gpui::{
    anchored, deferred, div, px, Anchor, AnyElement, AppContext, Context, Entity, FocusHandle,
    Focusable, FontWeight, Hsla, InteractiveElement, IntoElement, MouseButton, ParentElement,
    SharedString, StatefulInteractiveElement, Styled, Window,
};
use serde_json::{json, Value};
use zn_ui_state::backend::saved_search_full::{self, SavedSearchPreview};
use zn_ui_state::{
    AdvancedSearchOptionFlag, AppState, Collection, LibraryView, SavedSearchCondition,
    SavedSearchDef, SavedSearchOptions,
};
use zn_ui_theme::{
    button, icon, item_type_icon, parse_hex_color, toggle_switch, with_alpha, ButtonVariant,
    TextInputEvent, ThemeTokens, WhenExt, ZnTextInput,
};

use crate::OverlayHostView;

#[cfg(not(target_arch = "wasm32"))]
const PREVIEW_DEBOUNCE: Duration = Duration::from_millis(180);

/// Maximum nesting depth matching `zn_search::searches::eval::MAX_GROUP_DEPTH`.
const MAX_GROUP_DEPTH: usize = 16;

/// Values for the `annotationType` field (mirrors `zn_search::searches::catalogue::ANNOTATION_TYPES`).
const ANNOTATION_TYPES: &[(&str, zn_i18n::MsgId)] = &[
    ("highlight", zn_i18n::MsgId::NoteHighlight),
    ("note", zn_i18n::MsgId::ListChildNote),
    ("image", zn_i18n::MsgId::AdvSearchAnnotImage),
    ("ink", zn_i18n::MsgId::AdvSearchAnnotInk),
    ("underline", zn_i18n::MsgId::AdvSearchAnnotUnderline),
];

/// Values for the `attachmentStorageType` field (mirrors `zn_search::searches::catalogue::STORAGE_TYPES`).
const STORAGE_TYPES: &[(&str, zn_i18n::MsgId)] = &[
    ("stored", zn_i18n::MsgId::AdvSearchStorageStored),
    ("linked", zn_i18n::MsgId::AdvSearchStorageLinked),
];

/// Preset annotation highlight colors offered as swatch chips for `annotationColor`.
const ANNOTATION_COLORS: &[(&str, zn_i18n::MsgId)] = &[
    ("#ffd400", zn_i18n::MsgId::ColorYellow),
    ("#ff6666", zn_i18n::MsgId::ColorRed),
    ("#5fb236", zn_i18n::MsgId::ColorGreen),
    ("#2ea8e5", zn_i18n::MsgId::ColorBlue),
    ("#a28ae5", zn_i18n::MsgId::ColorPurple),
    ("#e56eee", zn_i18n::MsgId::ColorMagenta),
    ("#f19837", zn_i18n::MsgId::ColorOrange),
    ("#aaaaaa", zn_i18n::MsgId::ColorGray),
];

/// Entity level returned by the Advanced Search builder.
/// Mirrors `zn_search::searches::types::SearchResultLevel`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum ResultLevel {
    #[default]
    TopLevelItems,
    Attachments,
    Annotations,
    Notes,
}

impl ResultLevel {
    pub const ALL: &'static [ResultLevel] = &[
        ResultLevel::TopLevelItems,
        ResultLevel::Attachments,
        ResultLevel::Annotations,
        ResultLevel::Notes,
    ];

    #[cfg(test)]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::TopLevelItems => "topLevelItems",
            Self::Attachments => "attachments",
            Self::Annotations => "annotations",
            Self::Notes => "notes",
        }
    }

    #[cfg_attr(not(test), allow(dead_code))]
    pub fn from_id(s: &str) -> Option<Self> {
        match s {
            "topLevelItems" => Some(Self::TopLevelItems),
            "attachments" => Some(Self::Attachments),
            "annotations" => Some(Self::Annotations),
            "notes" => Some(Self::Notes),
            _ => None,
        }
    }

    pub fn label(self) -> SharedString {
        use zn_i18n::MsgId;
        zn_ui_theme::tr(match self {
            Self::TopLevelItems => MsgId::AdvSearchLevelTopItems,
            Self::Attachments => MsgId::ItemPaneSecAttachments,
            Self::Annotations => MsgId::ReaderTabAnnotations,
            Self::Notes => MsgId::ItemPaneSecNotes,
        })
    }

    const fn icon_name(self) -> &'static str {
        match self {
            Self::TopLevelItems => "layers",
            Self::Attachments => "paperclip",
            Self::Annotations => "highlighter",
            Self::Notes => "sticky-note",
        }
    }

    const fn selector(self) -> &'static str {
        match self {
            Self::TopLevelItems => "ss-level-top-level-items",
            Self::Attachments => "ss-level-attachments",
            Self::Annotations => "ss-level-annotations",
            Self::Notes => "ss-level-notes",
        }
    }

    fn count_label(self, count: i64) -> SharedString {
        use zn_i18n::MsgId;
        let id = match self {
            Self::TopLevelItems => MsgId::AdvSearchCountItems,
            Self::Attachments => MsgId::AdvSearchCountAttachments,
            Self::Annotations => MsgId::AdvSearchCountAnnotations,
            Self::Notes => MsgId::AdvSearchCountNotes,
        };
        zn_ui_theme::tr_plural(id, count.max(0) as u64, &[("count", zn_i18n::Arg::Int(count))])
    }

    fn matching_label(self, count: i64) -> SharedString {
        use zn_i18n::MsgId;
        let id = match self {
            Self::TopLevelItems => MsgId::AdvSearchMatchingItems,
            Self::Attachments => MsgId::AdvSearchMatchingAttachments,
            Self::Annotations => MsgId::AdvSearchMatchingAnnotations,
            Self::Notes => MsgId::AdvSearchMatchingNotes,
        };
        zn_ui_theme::tr_plural(id, count.max(0) as u64, &[("count", zn_i18n::Arg::Int(count))])
    }
}

/// Whether an operator takes no value (`isEmpty`, `isNotEmpty`).
pub fn is_valueless_operator(op: &str) -> bool {
    saved_search_full::canonical_operator(op)
        .map(saved_search_full::Operator::is_valueless)
        .unwrap_or(false)
}

/// Whether a condition carries usable criteria (either valueless or has non-empty value).
fn is_condition_active(operator: &str, value: &str) -> bool {
    is_valueless_operator(operator) || !value.trim().is_empty()
}

/// Convert `SavedSearchOptions` into `Vec<AdvancedSearchOptionFlag>` for tree-search APIs.
#[cfg_attr(not(test), allow(dead_code))]
fn options_to_flags(options: SavedSearchOptions) -> Vec<AdvancedSearchOptionFlag> {
    let mut flags = Vec::new();
    if options.include_parents_and_children {
        flags.push(AdvancedSearchOptionFlag::IncludeParentsAndChildren);
    }
    if options.search_subcollections {
        flags.push(AdvancedSearchOptionFlag::SearchSubcollections);
    }
    if options.top_level_only {
        flags.push(AdvancedSearchOptionFlag::TopLevelOnly);
    }
    if options.include_trash {
        flags.push(AdvancedSearchOptionFlag::IncludeTrash);
    }
    flags
}

// ------------------------------------------------------------------ pure condition tree model

/// Pure-data leaf condition used for serialization, quick-search prefill, and unit tests.
#[derive(Debug, Clone, PartialEq, Eq)]
struct DraftCondition {
    field: String,
    operator: String,
    value: String,
}

/// Pure-data node inside a nested boolean condition group.
#[derive(Debug, Clone, PartialEq, Eq)]
enum DraftNode {
    Leaf(DraftCondition),
    Group(DraftGroup),
}

/// Pure-data boolean group (`match_all == true` is AND, `false` is OR).
/// Matches `zn_search::searches::types::ConditionGroup`.
#[derive(Debug, Clone, PartialEq, Eq)]
struct DraftGroup {
    match_all: bool,
    children: Vec<DraftNode>,
}

impl Default for DraftGroup {
    fn default() -> Self {
        Self {
            match_all: true,
            children: Vec::new(),
        }
    }
}

impl DraftGroup {
    fn all(children: Vec<DraftNode>) -> Self {
        Self {
            match_all: true,
            children,
        }
    }

    fn blank_default() -> Self {
        Self {
            match_all: true,
            children: vec![DraftNode::Leaf(DraftCondition {
                field: "title".to_owned(),
                operator: "contains".to_owned(),
                value: String::new(),
            })],
        }
    }

    fn from_flat(match_all: bool, conditions: &[SavedSearchCondition]) -> Self {
        if conditions.is_empty() {
            return Self {
                match_all,
                children: vec![DraftNode::Leaf(DraftCondition {
                    field: "title".to_owned(),
                    operator: "contains".to_owned(),
                    value: String::new(),
                })],
            };
        }
        Self {
            match_all,
            children: conditions
                .iter()
                .map(|c| {
                    DraftNode::Leaf(DraftCondition {
                        field: c.field.clone(),
                        operator: c.operator.clone(),
                        value: c.value.clone(),
                    })
                })
                .collect(),
        }
    }

    /// True when this group contains no nested child groups.
    fn is_flat(&self) -> bool {
        self.children
            .iter()
            .all(|node| matches!(node, DraftNode::Leaf(_)))
    }

    /// Collect all leaf conditions in depth-first order.
    fn flatten_leaves(&self) -> Vec<SavedSearchCondition> {
        let mut out = Vec::new();
        self.collect_leaves(&mut out);
        out
    }

    fn collect_leaves(&self, out: &mut Vec<SavedSearchCondition>) {
        for child in &self.children {
            match child {
                DraftNode::Leaf(c) => out.push(SavedSearchCondition {
                    field: c.field.clone(),
                    operator: c.operator.clone(),
                    value: if is_valueless_operator(&c.operator) {
                        String::new()
                    } else {
                        c.value.trim().to_owned()
                    },
                }),
                DraftNode::Group(g) => g.collect_leaves(out),
            }
        }
    }

    /// Collect active leaf conditions (non-empty value or valueless operator).
    fn active_leaves(&self) -> Vec<SavedSearchCondition> {
        self.flatten_leaves()
            .into_iter()
            .filter(|c| is_condition_active(&c.operator, &c.value))
            .collect()
    }

    /// Drop inactive leaf rows and empty nested groups before persisting or compiling.
    fn prune_active(&self) -> Option<Self> {
        let mut kept = Vec::new();
        for child in &self.children {
            match child {
                DraftNode::Leaf(c) => {
                    if is_condition_active(&c.operator, &c.value) {
                        kept.push(DraftNode::Leaf(DraftCondition {
                            field: c.field.clone(),
                            operator: saved_search_full::canonical_operator(&c.operator)
                                .map(|op| op.as_str().to_owned())
                                .unwrap_or_else(|| c.operator.clone()),
                            value: if is_valueless_operator(&c.operator) {
                                String::new()
                            } else {
                                c.value.trim().to_owned()
                            },
                        }));
                    }
                }
                DraftNode::Group(g) => {
                    if let Some(sub) = g.prune_active() {
                        kept.push(DraftNode::Group(sub));
                    }
                }
            }
        }
        if kept.is_empty() {
            None
        } else {
            Some(Self {
                match_all: self.match_all,
                children: kept,
            })
        }
    }

    /// Serialize into the exact JSON format expected by `zn_search::searches::types::ConditionGroup`.
    #[cfg_attr(not(test), allow(dead_code))]
    fn to_json(&self) -> Value {
        let children: Vec<Value> = self
            .children
            .iter()
            .map(|node| match node {
                DraftNode::Leaf(c) => {
                    let op = saved_search_full::canonical_operator(&c.operator)
                        .map(|o| o.as_str())
                        .unwrap_or(c.operator.as_str());
                    let val = if is_valueless_operator(op) {
                        ""
                    } else {
                        c.value.trim()
                    };
                    json!({
                        "kind": "leaf",
                        "field": c.field,
                        "operator": op,
                        "value": val,
                    })
                }
                DraftNode::Group(g) => {
                    let mut obj = g.to_json();
                    if let Some(map) = obj.as_object_mut() {
                        map.insert("kind".to_owned(), Value::String("group".to_owned()));
                    }
                    obj
                }
            })
            .collect();
        json!({
            "matchAll": self.match_all,
            "children": children,
        })
    }

    /// Parse a JSON value matching `zn_search::searches::types::ConditionGroup`.
    #[cfg_attr(not(test), allow(dead_code))]
    fn from_json(value: &Value) -> Option<Self> {
        let obj = value.as_object()?;
        let match_all = obj
            .get("matchAll")
            .and_then(Value::as_bool)
            .unwrap_or(true);
        let children_val = obj.get("children")?.as_array()?;
        let mut children = Vec::with_capacity(children_val.len());
        for entry in children_val {
            let child_obj = entry.as_object()?;
            match child_obj.get("kind").and_then(Value::as_str) {
                Some("group") => {
                    if let Some(sub) = Self::from_json(entry) {
                        children.push(DraftNode::Group(sub));
                    }
                }
                Some("leaf") | None => {
                    let field = child_obj.get("field")?.as_str()?.to_owned();
                    let operator = child_obj
                        .get("operator")
                        .and_then(Value::as_str)
                        .unwrap_or("contains")
                        .to_owned();
                    let val = child_obj
                        .get("value")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_owned();
                    children.push(DraftNode::Leaf(DraftCondition {
                        field,
                        operator,
                        value: val,
                    }));
                }
                _ => {}
            }
        }
        Some(Self {
            match_all,
            children,
        })
    }

    /// Add a blank leaf condition to the group at `target_path` (empty slice = root).
    #[cfg(test)]
    fn add_leaf_at(&mut self, target_path: &[usize], cond: DraftCondition) -> bool {
        match target_path.split_first() {
            None => {
                self.children.push(DraftNode::Leaf(cond));
                true
            }
            Some((&idx, rest)) => match self.children.get_mut(idx) {
                Some(DraftNode::Group(g)) => g.add_leaf_at(rest, cond),
                _ => false,
            },
        }
    }

    /// Add a nested group under `target_path` (empty slice = root).
    #[cfg(test)]
    fn add_group_at(&mut self, target_path: &[usize], group: DraftGroup, depth: usize) -> bool {
        if depth >= MAX_GROUP_DEPTH {
            return false;
        }
        match target_path.split_first() {
            None => {
                self.children.push(DraftNode::Group(group));
                true
            }
            Some((&idx, rest)) => match self.children.get_mut(idx) {
                Some(DraftNode::Group(g)) => g.add_group_at(rest, group, depth + 1),
                _ => false,
            },
        }
    }

    /// Remove a direct child at `child_idx` inside the group at `parent_path`.
    #[cfg(test)]
    fn remove_child_at(&mut self, parent_path: &[usize], child_idx: usize) -> bool {
        match parent_path.split_first() {
            None => {
                if child_idx < self.children.len() {
                    self.children.remove(child_idx);
                    true
                } else {
                    false
                }
            }
            Some((&idx, rest)) => match self.children.get_mut(idx) {
                Some(DraftNode::Group(g)) => g.remove_child_at(rest, child_idx),
                _ => false,
            },
        }
    }
}

// ------------------------------------------------------------------ live GPUI tree state

struct Row {
    id: u64,
    field: String,
    operator: String,
    input: Entity<ZnTextInput>,
}

enum NodeState {
    Leaf(Row),
    Group(GroupState),
}

struct GroupState {
    id: u64,
    match_all: bool,
    children: Vec<NodeState>,
}

impl Default for GroupState {
    fn default() -> Self {
        Self {
            id: 0,
            match_all: true,
            children: Vec::new(),
        }
    }
}

impl GroupState {
    fn to_draft(&self, cx: &Context<OverlayHostView>) -> DraftGroup {
        let children = self
            .children
            .iter()
            .map(|node| match node {
                NodeState::Leaf(row) => DraftNode::Leaf(DraftCondition {
                    field: row.field.clone(),
                    operator: row.operator.clone(),
                    value: if is_valueless_operator(&row.operator) {
                        String::new()
                    } else {
                        row.input.read(cx).text().trim().to_owned()
                    },
                }),
                NodeState::Group(g) => DraftNode::Group(g.to_draft(cx)),
            })
            .collect();
        DraftGroup {
            match_all: self.match_all,
            children,
        }
    }

    fn is_flat(&self) -> bool {
        self.children
            .iter()
            .all(|node| matches!(node, NodeState::Leaf(_)))
    }

    fn first_row(&self) -> Option<&Row> {
        for child in &self.children {
            match child {
                NodeState::Leaf(row) => return Some(row),
                NodeState::Group(g) => {
                    if let Some(found) = g.first_row() {
                        return Some(found);
                    }
                }
            }
        }
        None
    }

    fn find_row(&self, id: u64) -> Option<&Row> {
        for child in &self.children {
            match child {
                NodeState::Leaf(row) if row.id == id => return Some(row),
                NodeState::Group(g) => {
                    if let Some(found) = g.find_row(id) {
                        return Some(found);
                    }
                }
                _ => {}
            }
        }
        None
    }

    fn find_row_mut(&mut self, id: u64) -> Option<&mut Row> {
        for child in &mut self.children {
            match child {
                NodeState::Leaf(row) if row.id == id => return Some(row),
                NodeState::Group(g) => {
                    if let Some(found) = g.find_row_mut(id) {
                        return Some(found);
                    }
                }
                _ => {}
            }
        }
        None
    }

    fn find_group_mut(&mut self, id: u64) -> Option<&mut GroupState> {
        if self.id == id {
            return Some(self);
        }
        for child in &mut self.children {
            if let NodeState::Group(g) = child
                && let Some(found) = g.find_group_mut(id)
            {
                return Some(found);
            }
        }
        None
    }

    fn group_depth(&self, id: u64, depth: usize) -> Option<usize> {
        if self.id == id {
            return Some(depth);
        }
        for child in &self.children {
            if let NodeState::Group(g) = child
                && let Some(found) = g.group_depth(id, depth + 1)
            {
                return Some(found);
            }
        }
        None
    }

    fn remove_row(&mut self, id: u64) -> bool {
        if let Some(pos) = self
            .children
            .iter()
            .position(|c| matches!(c, NodeState::Leaf(r) if r.id == id))
        {
            self.children.remove(pos);
            return true;
        }
        for child in &mut self.children {
            if let NodeState::Group(g) = child
                && g.remove_row(id)
            {
                return true;
            }
        }
        false
    }

    fn remove_group(&mut self, id: u64) -> bool {
        if let Some(pos) = self
            .children
            .iter()
            .position(|c| matches!(c, NodeState::Group(g) if g.id == id))
        {
            self.children.remove(pos);
            return true;
        }
        for child in &mut self.children {
            if let NodeState::Group(g) = child
                && g.remove_group(id)
            {
                return true;
            }
        }
        false
    }

    fn leaf_count(&self) -> usize {
        self.children
            .iter()
            .map(|c| match c {
                NodeState::Leaf(_) => 1,
                NodeState::Group(g) => g.leaf_count(),
            })
            .sum()
    }
}

/// State of the Advanced Search window while it is open.
pub struct AdvancedSearchState {
    edit_key: Option<String>,
    save_prompt_open: bool,
    result_level: ResultLevel,
    options: SavedSearchOptions,
    root_group: GroupState,
    next_id: u64,
    /// Which leaf row (by stable `row.id`) has its field (`true`) or operator (`false`) picker open.
    expanded_picker: Option<(u64, bool)>,
    more_fields_open: bool,
    preview: SavedSearchPreview,
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    preview_generation: u64,
    preview_loading: bool,
}

impl Default for AdvancedSearchState {
    fn default() -> Self {
        Self {
            edit_key: None,
            save_prompt_open: false,
            result_level: ResultLevel::TopLevelItems,
            options: SavedSearchOptions::default(),
            root_group: GroupState::default(),
            next_id: 1,
            expanded_picker: None,
            more_fields_open: false,
            preview: SavedSearchPreview::default(),
            preview_generation: 0,
            preview_loading: false,
        }
    }
}

impl AdvancedSearchState {
    fn alloc_id(&mut self) -> u64 {
        let id = self.next_id;
        self.next_id = self.next_id.wrapping_add(1);
        id
    }

    /// Whether the Saved Search name box is currently visible.
    pub fn show_name_field(&self) -> bool {
        self.edit_key.is_some() || self.save_prompt_open
    }

    /// Focus handle for the first condition's value input, used when opening Advanced Search
    /// directly in run-first mode (without a name box).
    pub fn first_value_focus_handle(&self, cx: &Context<OverlayHostView>) -> Option<FocusHandle> {
        self.root_group
            .first_row()
            .filter(|r| !is_valueless_operator(&r.operator))
            .map(|r| r.input.read(cx).focus_handle(cx))
    }

    fn draft_tree(&self, cx: &Context<OverlayHostView>) -> DraftGroup {
        self.root_group.to_draft(cx)
    }

    fn refresh_preview(
        &mut self,
        state: &Entity<AppState>,
        cx: &mut Context<OverlayHostView>,
    ) {
        self.preview_generation = self.preview_generation.wrapping_add(1);
        let draft = self.draft_tree(cx);
        let active = draft.active_leaves();
        if active.is_empty() {
            self.preview = SavedSearchPreview::default();
            self.preview_loading = false;
            return;
        }
        let options = self.options;
        let match_all = self.root_group.match_all;

        #[cfg(not(target_arch = "wasm32"))]
        if state.read(cx).db_path_for_readonly().is_some() {
            let generation = self.preview_generation;
            self.preview_loading = true;
            cx.spawn(async move |this: WeakEntity<OverlayHostView>, cx: &mut AsyncApp| {
                cx.background_executor().timer(PREVIEW_DEBOUNCE).await;
                let _ = this.update(cx, |view, cx| {
                    if view.advanced_search.preview_generation != generation {
                        return;
                    }
                    view.advanced_search.preview = view
                        .state
                        .read(cx)
                        .preview_saved_search(match_all, &active, options, 100);
                    view.advanced_search.preview_loading = false;
                    cx.notify();
                });
            })
            .detach();
            return;
        }

        self.preview = state
            .read(cx)
            .preview_saved_search(match_all, &active, options, 100);
        self.preview_loading = false;
    }

    fn suggested_name(&self, cx: &Context<OverlayHostView>) -> String {
        let Some(first) = self.draft_tree(cx).active_leaves().into_iter().next() else {
            return zn_ui_theme::tr(zn_i18n::MsgId::AdvSearchUntitled).to_string();
        };
        let label = saved_search_full::field_label(&first.field);
        let operator = saved_search_full::operator_label(&first.operator);
        let summary = if is_valueless_operator(&first.operator) {
            format!("{label} {operator}")
        } else {
            format!("{label} {operator} {}", first.value.trim())
        };
        summary.chars().take(60).collect()
    }

    /// Apply the current conditions to the library view without saving a Saved Search.
    pub fn run(
        &mut self,
        state: &Entity<AppState>,
        cx: &mut Context<OverlayHostView>,
    ) {
        self.preview_generation = self.preview_generation.wrapping_add(1);
        self.preview_loading = false;
        let draft = self.draft_tree(cx);
        let conditions = draft.active_leaves();
        let options = self.options;
        let match_all = self.root_group.match_all;
        // NOTE(C3 wiring): Once `zn-ui-state` lands `AppState::run_advanced_search_tree` and
        // re-exports `ConditionGroup` / `SearchResultLevel`, switch nested or non-top-level
        // searches to call `st.run_advanced_search_tree(tree, result_level, flags, cx)` while
        // keeping `run_saved_search_now` as the flat top-level fallback.
        let _ = (self.result_level, options_to_flags(options), draft.is_flat());
        state.update(cx, |st, cx| {
            st.open_dialog = None;
            st.run_saved_search_now(match_all, conditions, options, cx);
        });
        cx.notify();
    }

    /// Save (or update) the current conditions as a persistent Saved Search.
    pub fn save(
        &mut self,
        text: &str,
        state: &Entity<AppState>,
        cx: &mut Context<OverlayHostView>,
    ) {
        self.preview_generation = self.preview_generation.wrapping_add(1);
        self.preview_loading = false;
        let draft = self.draft_tree(cx);
        let conditions = draft.active_leaves();
        let options = self.options;
        let match_all = self.root_group.match_all;
        let edit_key = self.edit_key.clone();
        let name = if text.trim().is_empty() {
            self.suggested_name(cx)
        } else {
            text.trim().to_owned()
        };
        // NOTE(C3 wiring): Once `zn-ui-state` persists `condition_tree` and `result_level`
        // alongside flat `conditions`, pass the pruned draft tree and `result_level` here.
        let _ = (self.result_level, draft.prune_active().map(|g| g.to_json()));
        state.update(cx, |st, cx| {
            st.open_dialog = None;
            st.save_saved_search_with_options(
                edit_key.as_deref(),
                &name,
                match_all,
                conditions,
                options,
                cx,
            );
        });
        cx.notify();
    }

    /// Submit from the name box or a value box: saves when editing or when the save section is
    /// open; otherwise runs the advanced search immediately without saving.
    pub fn submit(
        &mut self,
        text: &str,
        state: &Entity<AppState>,
        cx: &mut Context<OverlayHostView>,
    ) {
        if self.show_name_field() {
            self.save(text, state, cx);
        } else {
            self.run(state, cx);
        }
    }
}

fn make_row(
    id: u64,
    field: &str,
    operator: &str,
    value: &str,
    cx: &mut Context<OverlayHostView>,
) -> Row {
    let canonical = saved_search_full::canonical_operator(operator)
        .or_else(|| saved_search_full::operators_for(field).first().copied())
        .unwrap_or(saved_search_full::Operator::Contains);
    let hint = saved_search_full::value_placeholder(
        saved_search_full::field_kind(field),
        canonical,
    );
    let operator = canonical.as_str().to_owned();
    let val = if canonical.is_valueless() {
        String::new()
    } else {
        value.to_owned()
    };
    let input = cx.new(move |cx| {
        let mut inp = ZnTextInput::new(hint.to_string(), cx).with_bordered().with_font_size(12.5);
        if !val.is_empty() {
            inp.set_text(val, cx);
        }
        inp
    });
    cx.subscribe(&input, |this, _inp, event: &TextInputEvent, cx| {
        zn_ui_theme::hot_call(|| match event {
            TextInputEvent::Submit(_) => this.submit_active_dialog(cx),
            TextInputEvent::Cancel => this.close_dialog(cx),
            TextInputEvent::Changed(_) => {
                this.advanced_search.refresh_preview(&this.state, cx);
                cx.notify();
            }
        })
    })
    .detach();
    Row {
        id,
        field: field.to_owned(),
        operator,
        input,
    }
}

fn build_group_state(
    draft: &DraftGroup,
    next_id: &mut u64,
    cx: &mut Context<OverlayHostView>,
) -> GroupState {
    let id = *next_id;
    *next_id = next_id.wrapping_add(1);
    let mut children = Vec::with_capacity(draft.children.len());
    for node in &draft.children {
        match node {
            DraftNode::Leaf(c) => {
                let row_id = *next_id;
                *next_id = next_id.wrapping_add(1);
                children.push(NodeState::Leaf(make_row(
                    row_id,
                    &c.field,
                    &c.operator,
                    &c.value,
                    cx,
                )));
            }
            DraftNode::Group(g) => {
                children.push(NodeState::Group(build_group_state(g, next_id, cx)));
            }
        }
    }
    GroupState {
        id,
        match_all: draft.match_all,
        children,
    }
}

fn load_draft(
    st: &mut AdvancedSearchState,
    draft: &DraftGroup,
    cx: &mut Context<OverlayHostView>,
) {
    let mut next_id = 0u64;
    st.root_group = build_group_state(draft, &mut next_id, cx);
    st.next_id = next_id;
}

/// Open the window for an advanced search, pre-populating any active ad-hoc filter or
/// parsing the quick-search bar query into structured condition rows.
pub fn open_new(
    st: &mut AdvancedSearchState,
    state: &Entity<AppState>,
    cx: &mut Context<OverlayHostView>,
) {
    let (active_adv, filter_query, prompt_save) = {
        let app = state.read(cx);
        (
            app.active_advanced_search.clone(),
            app.filter_query.clone(),
            app.saved_search_prompt_save,
        )
    };
    st.edit_key = None;
    st.save_prompt_open = prompt_save;
    st.result_level = ResultLevel::TopLevelItems;
    st.expanded_picker = None;
    st.more_fields_open = false;
    st.preview = SavedSearchPreview::default();
    st.preview_loading = false;
    match active_adv {
        Some(adv) if !adv.conditions.is_empty() => {
            st.options = adv.options;
            let draft = DraftGroup::from_flat(adv.match_all, &adv.conditions);
            load_draft(st, &draft, cx);
        }
        _ => {
            st.options = SavedSearchOptions::default();
            let draft = if !filter_query.trim().is_empty() {
                parse_quick_query_to_group(filter_query.trim())
                    .filter(|g| !g.children.is_empty())
                    .unwrap_or_else(DraftGroup::blank_default)
            } else {
                DraftGroup::blank_default()
            };
            load_draft(st, &draft, cx);
        }
    }
    st.refresh_preview(state, cx);
}

/// Open the window for the saved search `key` (a missing definition starts a fresh search).
pub fn open_edit(
    st: &mut AdvancedSearchState,
    key: &str,
    def: Option<SavedSearchDef>,
    state: &Entity<AppState>,
    cx: &mut Context<OverlayHostView>,
) {
    st.edit_key = Some(key.to_owned());
    st.save_prompt_open = true;
    st.result_level = ResultLevel::TopLevelItems;
    st.expanded_picker = None;
    st.more_fields_open = false;
    st.preview = SavedSearchPreview::default();
    st.preview_loading = false;
    match def {
        Some(def) => {
            st.options = def.options;
            let draft = DraftGroup::from_flat(def.match_all, &def.conditions);
            load_draft(st, &draft, cx);
        }
        None => {
            st.options = SavedSearchOptions::default();
            load_draft(st, &DraftGroup::blank_default(), cx);
        }
    }
    st.refresh_preview(state, cx);
}

/// The name to put in the name box when the window opens.
pub fn edit_name(def: Option<&SavedSearchDef>) -> String {
    def.map(|d| d.name.clone()).unwrap_or_default()
}

// ------------------------------------------------------------------ quick-search prefill parser

fn resolve_quick_shorthand(prefix: &str) -> Option<(&'static str, &'static str)> {
    match prefix.to_ascii_lowercase().as_str() {
        "by" | "author" | "creator" => Some(("creator", "contains")),
        "after" => Some(("date", "isAfter")),
        "before" => Some(("date", "isBefore")),
        "year" => Some(("year", "is")),
        "tag" => Some(("tag", "is")),
        "title" => Some(("title", "contains")),
        "type" | "itemtype" => Some(("itemType", "is")),
        "doi" => Some(("DOI", "contains")),
        "venue" | "journal" | "publication" | "publicationtitle" => {
            Some(("publicationTitle", "contains"))
        }
        "collection" => Some(("collection", "is")),
        "note" => Some(("note", "contains")),
        "abstract" | "abstractnote" => Some(("abstractNote", "contains")),
        "publisher" => Some(("publisher", "contains")),
        "language" => Some(("language", "is")),
        "annotationtype" => Some(("annotationType", "is")),
        "annotationcolor" => Some(("annotationColor", "is")),
        "annotationauthor" => Some(("annotationAuthor", "contains")),
        "storagetype" | "attachmentstoragetype" => Some(("attachmentStorageType", "is")),
        "filetype" | "attachmentfiletype" => Some(("attachmentFileType", "is")),
        _ => None,
    }
}

fn resolve_quick_nl_field(word: &str) -> Option<&'static str> {
    match word.to_ascii_lowercase().as_str() {
        "title" => Some("title"),
        "creator" | "author" | "by" => Some("creator"),
        "year" => Some("year"),
        "date" => Some("date"),
        "dateadded" => Some("dateAdded"),
        "datemodified" => Some("dateModified"),
        "publication" | "publicationtitle" | "venue" | "journal" => Some("publicationTitle"),
        "type" | "itemtype" => Some("itemType"),
        "tag" => Some("tag"),
        "collection" => Some("collection"),
        "note" => Some("note"),
        "doi" => Some("DOI"),
        "abstract" | "abstractnote" => Some("abstractNote"),
        "publisher" => Some("publisher"),
        "isbn" => Some("ISBN"),
        "issn" => Some("ISSN"),
        "url" => Some("url"),
        "volume" => Some("volume"),
        "issue" => Some("issue"),
        "pages" => Some("pages"),
        "language" => Some("language"),
        "attachmentfiletype" | "filetype" => Some("attachmentFileType"),
        "attachmentstoragetype" | "storagetype" => Some("attachmentStorageType"),
        "attachmentlastread" | "lastread" => Some("attachmentLastRead"),
        "fulltextcontent" | "fulltext" => Some("fulltextContent"),
        "annotationtype" => Some("annotationType"),
        "annotationcolor" => Some("annotationColor"),
        "annotationauthor" => Some("annotationAuthor"),
        "annotationcount" => Some("annotationCount"),
        "attachmentcount" => Some("attachmentCount"),
        "notecount" => Some("noteCount"),
        "tagcount" => Some("tagCount"),
        "anyfield" => Some("anyField"),
        _ => None,
    }
}

fn resolve_quick_nl_operator(word: &str) -> Option<&'static str> {
    match word.to_ascii_lowercase().as_str() {
        "is" => Some("is"),
        "isnot" | "!=" => Some("isNot"),
        "contains" => Some("contains"),
        "doesnotcontain" => Some("doesNotContain"),
        "beginswith" | "startswith" => Some("beginsWith"),
        "isbefore" | "before" | "<" => Some("isBefore"),
        "isafter" | "after" | ">" => Some("isAfter"),
        "isinthelast" => Some("isInTheLast"),
        "isempty" => Some("isEmpty"),
        "isnotempty" => Some("isNotEmpty"),
        "isgreaterthan" => Some("isGreaterThan"),
        "islessthan" => Some("isLessThan"),
        _ => None,
    }
}

fn negate_op_str(op: &str) -> &'static str {
    match op {
        "is" => "isNot",
        "isNot" => "is",
        "contains" => "doesNotContain",
        "doesNotContain" => "contains",
        "isEmpty" => "isNotEmpty",
        "isNotEmpty" => "isEmpty",
        "isBefore" => "isAfter",
        "isAfter" => "isBefore",
        "isGreaterThan" => "isLessThan",
        "isLessThan" => "isGreaterThan",
        "beginsWith" => "beginsWith",
        "isInTheLast" => "isInTheLast",
        _ => "doesNotContain",
    }
}

fn is_period_unit(s: &str) -> bool {
    let lower = s.to_ascii_lowercase();
    let base = lower.strip_suffix('s').unwrap_or(&lower);
    matches!(base, "day" | "week" | "month" | "year")
}

#[derive(Debug, Clone)]
enum QTok<'a> {
    LParen,
    RParen,
    And,
    Or,
    Not,
    Shorthand {
        field: &'static str,
        operator: &'static str,
        value: String,
    },
    Quoted(String),
    Word(&'a str),
}

fn scan_q_quoted(input: &str, open_pos: usize) -> (String, usize) {
    let bytes = input.as_bytes();
    let mut i = open_pos + 1;
    let mut out = String::new();
    while i < bytes.len() {
        let b = bytes[i];
        if b == b'\\' && i + 1 < bytes.len() && matches!(bytes[i + 1], b'"' | b'\\') {
            out.push(bytes[i + 1] as char);
            i += 2;
            continue;
        }
        if b == b'"' {
            return (out, i + 1);
        }
        let ch = input[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    (out, bytes.len())
}

fn lex_quick(input: &str) -> Vec<QTok<'_>> {
    let bytes = input.as_bytes();
    let mut tokens = Vec::new();
    let mut pos = 0usize;

    while pos < bytes.len() {
        let ch = input[pos..].chars().next().unwrap();
        if ch.is_whitespace() || ch == '\u{FEFF}' {
            pos += ch.len_utf8();
            continue;
        }
        match ch {
            '(' => {
                tokens.push(QTok::LParen);
                pos += 1;
                continue;
            }
            ')' => {
                tokens.push(QTok::RParen);
                pos += 1;
                continue;
            }
            '"' => {
                let (text, next) = scan_q_quoted(input, pos);
                tokens.push(QTok::Quoted(text));
                pos = next;
                continue;
            }
            '-' if pos + 1 < bytes.len() => {
                let next_ch = input[pos + 1..].chars().next().unwrap();
                if !next_ch.is_whitespace() && next_ch != '\u{FEFF}' && next_ch != ')' {
                    tokens.push(QTok::Not);
                    pos += 1;
                    continue;
                }
            }
            _ => {}
        }

        let start = pos;
        let mut end = pos;
        let mut first_colon: Option<usize> = None;
        while end < bytes.len() {
            let b = bytes[end];
            if b < 0x80 {
                if b.is_ascii_whitespace() || matches!(b, b'(' | b')' | b'"') {
                    break;
                }
                if b == b':' && first_colon.is_none() {
                    first_colon = Some(end);
                }
                end += 1;
            } else {
                let c = input[end..].chars().next().unwrap();
                if c.is_whitespace() || c == '\u{FEFF}' {
                    break;
                }
                end += c.len_utf8();
            }
        }

        if let Some(colon) = first_colon
            && let Some((field, operator)) = resolve_quick_shorthand(&input[start..colon])
        {
            let after_colon = colon + 1;
            if after_colon < bytes.len() && bytes[after_colon] == b'"' {
                let (value, next) = scan_q_quoted(input, after_colon);
                tokens.push(QTok::Shorthand {
                    field,
                    operator,
                    value,
                });
                pos = next;
                continue;
            }
            if after_colon < end {
                tokens.push(QTok::Shorthand {
                    field,
                    operator,
                    value: input[after_colon..end].to_owned(),
                });
                pos = end;
                continue;
            }
        }

        let raw = &input[start..end];
        if raw.eq_ignore_ascii_case("and") || raw == "&&" {
            tokens.push(QTok::And);
        } else if raw.eq_ignore_ascii_case("or") || raw == "||" {
            tokens.push(QTok::Or);
        } else if raw.eq_ignore_ascii_case("not") {
            tokens.push(QTok::Not);
        } else {
            tokens.push(QTok::Word(raw));
        }
        pos = end;
    }

    tokens
}

#[derive(Debug, Clone)]
enum QExpr {
    Term(String),
    Field(DraftCondition),
    Not(Box<QExpr>),
    And(Vec<QExpr>),
    Or(Vec<QExpr>),
}

struct QParser<'a> {
    toks: Vec<QTok<'a>>,
    pos: usize,
}

impl<'a> QParser<'a> {
    fn peek(&self) -> Option<&QTok<'a>> {
        self.toks.get(self.pos)
    }

    fn parse_or(&mut self) -> Option<QExpr> {
        let first = self.parse_and()?;
        let mut items = vec![first];
        while matches!(self.peek(), Some(QTok::Or)) {
            self.pos += 1;
            if let Some(rhs) = self.parse_and() {
                items.push(rhs);
            }
        }
        if items.len() == 1 {
            items.pop()
        } else {
            Some(QExpr::Or(items))
        }
    }

    fn parse_and(&mut self) -> Option<QExpr> {
        let first = self.parse_not()?;
        let mut items = vec![first];
        loop {
            match self.peek() {
                Some(QTok::And) => {
                    self.pos += 1;
                    if let Some(rhs) = self.parse_not() {
                        items.push(rhs);
                    }
                }
                None | Some(QTok::Or) | Some(QTok::RParen) => break,
                _ => {
                    if let Some(rhs) = self.parse_not() {
                        items.push(rhs);
                    } else {
                        break;
                    }
                }
            }
        }
        if items.len() == 1 {
            items.pop()
        } else {
            Some(QExpr::And(items))
        }
    }

    fn parse_not(&mut self) -> Option<QExpr> {
        if matches!(self.peek(), Some(QTok::Not)) {
            self.pos += 1;
            return self.parse_not().map(|inner| QExpr::Not(Box::new(inner)));
        }
        self.parse_primary()
    }

    fn parse_primary(&mut self) -> Option<QExpr> {
        loop {
            let tok = self.toks.get(self.pos)?.clone();
            match tok {
                QTok::LParen => {
                    self.pos += 1;
                    let inner = self.parse_or();
                    if matches!(self.peek(), Some(QTok::RParen)) {
                        self.pos += 1;
                    }
                    if inner.is_some() {
                        return inner;
                    }
                }
                QTok::RParen | QTok::And | QTok::Or => {
                    self.pos += 1;
                }
                QTok::Not => return self.parse_not(),
                QTok::Shorthand {
                    field,
                    operator,
                    value,
                } => {
                    self.pos += 1;
                    if value.is_empty() && !is_valueless_operator(operator) {
                        continue;
                    }
                    return Some(QExpr::Field(DraftCondition {
                        field: field.to_owned(),
                        operator: operator.to_owned(),
                        value,
                    }));
                }
                QTok::Quoted(text) => {
                    self.pos += 1;
                    if text.is_empty() {
                        continue;
                    }
                    return Some(QExpr::Term(text));
                }
                QTok::Word(raw) => {
                    if let Some(field) = resolve_quick_nl_field(raw)
                        && let Some(QTok::Word(op_raw)) = self.toks.get(self.pos + 1)
                        && let Some(op) = resolve_quick_nl_operator(op_raw)
                    {
                        if is_valueless_operator(op) {
                            self.pos += 2;
                            return Some(QExpr::Field(DraftCondition {
                                field: field.to_owned(),
                                operator: op.to_owned(),
                                value: String::new(),
                            }));
                        }
                        match self.toks.get(self.pos + 2).cloned() {
                            Some(QTok::Quoted(text)) => {
                                self.pos += 3;
                                return Some(QExpr::Field(DraftCondition {
                                    field: field.to_owned(),
                                    operator: op.to_owned(),
                                    value: text,
                                }));
                            }
                            Some(QTok::Word(vw)) => {
                                if op == "isInTheLast"
                                    && vw.bytes().all(|b| b.is_ascii_digit())
                                    && let Some(QTok::Word(uw)) = self.toks.get(self.pos + 3)
                                    && is_period_unit(uw)
                                {
                                    self.pos += 4;
                                    return Some(QExpr::Field(DraftCondition {
                                        field: field.to_owned(),
                                        operator: op.to_owned(),
                                        value: format!("{vw} {uw}"),
                                    }));
                                }
                                self.pos += 3;
                                return Some(QExpr::Field(DraftCondition {
                                    field: field.to_owned(),
                                    operator: op.to_owned(),
                                    value: vw.to_owned(),
                                }));
                            }
                            _ => {
                                self.pos += 1;
                                return Some(QExpr::Term(raw.to_owned()));
                            }
                        }
                    }
                    self.pos += 1;
                    return Some(QExpr::Term(raw.to_owned()));
                }
            }
        }
    }
}

fn qexpr_to_node(expr: QExpr, negated: bool) -> DraftNode {
    match expr {
        QExpr::Term(text) => DraftNode::Leaf(DraftCondition {
            field: "anyField".to_owned(),
            operator: if negated {
                "doesNotContain".to_owned()
            } else {
                "contains".to_owned()
            },
            value: text,
        }),
        QExpr::Field(c) => DraftNode::Leaf(DraftCondition {
            field: c.field,
            operator: if negated {
                negate_op_str(&c.operator).to_owned()
            } else {
                c.operator
            },
            value: c.value,
        }),
        QExpr::Not(inner) => qexpr_to_node(*inner, !negated),
        QExpr::And(children) => {
            let match_all = !negated;
            let nodes = flatten_group_children(
                match_all,
                children.into_iter().map(|c| qexpr_to_node(c, negated)),
            );
            DraftNode::Group(DraftGroup {
                match_all,
                children: nodes,
            })
        }
        QExpr::Or(children) => {
            let match_all = negated;
            let nodes = flatten_group_children(
                match_all,
                children.into_iter().map(|c| qexpr_to_node(c, negated)),
            );
            DraftNode::Group(DraftGroup {
                match_all,
                children: nodes,
            })
        }
    }
}

fn flatten_group_children(
    match_all: bool,
    iter: impl Iterator<Item = DraftNode>,
) -> Vec<DraftNode> {
    let mut out = Vec::new();
    for node in iter {
        match node {
            DraftNode::Group(sub) if sub.match_all == match_all => out.extend(sub.children),
            other => out.push(other),
        }
    }
    out
}

/// Convert a quick-search bar query into a structured `DraftGroup` for prefill.
/// Mirrors `zn_search::search::quick::quick_query_to_advanced_conditions`.
fn parse_quick_query_to_group(input: &str) -> Option<DraftGroup> {
    let toks = lex_quick(input);
    if toks.is_empty() {
        return None;
    }
    let mut parser = QParser { toks, pos: 0 };
    let mut parts = Vec::new();
    while parser.pos < parser.toks.len() {
        if let Some(expr) = parser.parse_or() {
            parts.push(expr);
        } else {
            break;
        }
    }
    let expr = match parts.len() {
        0 => return None,
        1 => parts.pop()?,
        _ => QExpr::And(parts),
    };
    match qexpr_to_node(expr, false) {
        DraftNode::Group(g) => Some(g),
        leaf @ DraftNode::Leaf(_) => Some(DraftGroup::all(vec![leaf])),
    }
}

// ------------------------------------------------------------------ row / group mutations

/// Whether both fields take the same values: any text, a date, or an entry of the same list.
fn takes_the_same_values(a: saved_search_full::FieldKind, b: saved_search_full::FieldKind) -> bool {
    use saved_search_full::FieldKind::*;
    let text = |kind| matches!(kind, Text | Creator | Tag | Any | Note | Fulltext | AnnotationAuthor);
    let date = |kind| matches!(kind, Date | Datetime | AttachmentLastRead);
    a == b || (text(a) && text(b)) || (date(a) && date(b))
}

/// Choose a field for a row. The value and the operator stay when the new field can have them.
fn pick_field(
    this: &mut OverlayHostView,
    row_id: u64,
    field: String,
    cx: &mut Context<OverlayHostView>,
) {
    let kind = saved_search_full::field_kind(&field);
    let operators = saved_search_full::operators_for(&field);
    if let Some(row) = this.advanced_search.root_group.find_row_mut(row_id) {
        let keep = takes_the_same_values(saved_search_full::field_kind(&row.field), kind);
        let operator = saved_search_full::canonical_operator(&row.operator)
            .filter(|operator| keep && operators.contains(operator))
            .or_else(|| operators.first().copied())
            .unwrap_or(saved_search_full::Operator::Contains);
        let hint = saved_search_full::value_placeholder(kind, operator);
        row.field = field;
        row.operator = operator.as_str().to_owned();
        row.input.update(cx, |input, cx| {
            input.set_placeholder(hint.to_string(), cx);
            if !keep {
                input.set_text("", cx);
            }
        });
    }
    this.advanced_search.expanded_picker = None;
    this.advanced_search.refresh_preview(&this.state, cx);
    cx.notify();
}

/// Whether a date condition has a period ("3 months") where the operator needs a date, or the other way round.
fn is_date_for_period(field: &str, operator: saved_search_full::Operator, value: &str) -> bool {
    use saved_search_full::Operator::IsInTheLast;
    if value.trim().is_empty()
        || operator.is_valueless()
        || !saved_search_full::operators_for(field).contains(&IsInTheLast)
    {
        return false;
    }
    let unit = value.trim().trim_start_matches(|c: char| c.is_ascii_digit()).trim();
    is_period_unit(unit) != (operator == IsInTheLast)
}

/// Choose an operator for a row. The value stays when the operator can have it: the user may only have picked the
/// wrong one first.
fn pick_operator(
    this: &mut OverlayHostView,
    row_id: u64,
    operator: saved_search_full::Operator,
    cx: &mut Context<OverlayHostView>,
) {
    let fallback_ph = zn_i18n::t(zn_i18n::MsgId::AdvSearchMatchValuePh);
    let hint = this
        .advanced_search
        .root_group
        .find_row(row_id)
        .map(|row| {
            saved_search_full::value_placeholder(
                saved_search_full::field_kind(&row.field),
                operator,
            )
        })
        .unwrap_or(fallback_ph);
    if let Some(row) = this.advanced_search.root_group.find_row_mut(row_id) {
        row.operator = operator.as_str().to_owned();
        let field = &row.field;
        row.input.update(cx, |input, cx| {
            input.set_placeholder(hint.to_string(), cx);
            if is_date_for_period(field, operator, input.text()) {
                input.set_text("", cx);
            }
        });
    }
    this.advanced_search.expanded_picker = None;
    this.advanced_search.refresh_preview(&this.state, cx);
    cx.notify();
}

fn set_row_value(
    this: &mut OverlayHostView,
    row_id: u64,
    value: String,
    cx: &mut Context<OverlayHostView>,
) {
    if let Some(row) = this.advanced_search.root_group.find_row(row_id) {
        row.input.update(cx, |input, cx| input.set_text(value, cx));
    }
    this.advanced_search.refresh_preview(&this.state, cx);
    cx.notify();
}

fn add_condition_to_group(
    this: &mut OverlayHostView,
    group_id: u64,
    cx: &mut Context<OverlayHostView>,
) {
    let row_id = this.advanced_search.alloc_id();
    let row = make_row(row_id, "title", "contains", "", cx);
    if let Some(group) = this.advanced_search.root_group.find_group_mut(group_id) {
        group.children.push(NodeState::Leaf(row));
    }
    this.advanced_search.expanded_picker = None;
    this.advanced_search.refresh_preview(&this.state, cx);
    cx.notify();
}

fn add_child_group(
    this: &mut OverlayHostView,
    parent_group_id: u64,
    cx: &mut Context<OverlayHostView>,
) {
    let Some(depth) = this
        .advanced_search
        .root_group
        .group_depth(parent_group_id, 0)
    else {
        return;
    };
    if depth + 1 >= MAX_GROUP_DEPTH {
        return;
    }
    let child_group_id = this.advanced_search.alloc_id();
    let row_id = this.advanced_search.alloc_id();
    let default_match_all = this
        .advanced_search
        .root_group
        .find_group_mut(parent_group_id)
        .map(|g| !g.match_all)
        .unwrap_or(false);
    let row = make_row(row_id, "title", "contains", "", cx);
    let child = GroupState {
        id: child_group_id,
        match_all: default_match_all,
        children: vec![NodeState::Leaf(row)],
    };
    if let Some(parent) = this
        .advanced_search
        .root_group
        .find_group_mut(parent_group_id)
    {
        parent.children.push(NodeState::Group(child));
    }
    this.advanced_search.expanded_picker = None;
    this.advanced_search.refresh_preview(&this.state, cx);
    cx.notify();
}

fn remove_condition_row(
    this: &mut OverlayHostView,
    row_id: u64,
    cx: &mut Context<OverlayHostView>,
) {
    this.advanced_search.expanded_picker = None;
    let total_leaves = this.advanced_search.root_group.leaf_count();
    if total_leaves <= 1 {
        if let Some(row) = this.advanced_search.root_group.find_row_mut(row_id) {
            row.field = "title".into();
            row.operator = "contains".into();
            row.input.update(cx, |input, cx| {
                input.set_placeholder(zn_ui_theme::tr(zn_i18n::MsgId::AdvSearchMatchValuePh), cx);
                input.set_text("", cx);
            });
        }
    } else {
        this.advanced_search.root_group.remove_row(row_id);
        if this.advanced_search.root_group.children.is_empty() {
            let new_id = this.advanced_search.alloc_id();
            let row = make_row(new_id, "title", "contains", "", cx);
            this.advanced_search
                .root_group
                .children
                .push(NodeState::Leaf(row));
        }
    }
    this.advanced_search.refresh_preview(&this.state, cx);
    cx.notify();
}

fn remove_child_group(
    this: &mut OverlayHostView,
    group_id: u64,
    cx: &mut Context<OverlayHostView>,
) {
    if group_id == this.advanced_search.root_group.id {
        return;
    }
    this.advanced_search.expanded_picker = None;
    this.advanced_search.root_group.remove_group(group_id);
    if this.advanced_search.root_group.children.is_empty() {
        let new_id = this.advanced_search.alloc_id();
        let row = make_row(new_id, "title", "contains", "", cx);
        this.advanced_search
            .root_group
            .children
            .push(NodeState::Leaf(row));
    }
    this.advanced_search.refresh_preview(&this.state, cx);
    cx.notify();
}

fn open_result(this: &mut OverlayHostView, key: String, cx: &mut Context<OverlayHostView>) {
    this.state.update(cx, |st, cx| {
        st.open_dialog = None;
        st.set_view(LibraryView::MyLibrary, cx);
        st.select_item(key, 0, false, false, cx);
    });
}

// ------------------------------------------------------------------ UI building blocks

fn dialog_title(title: impl Into<SharedString>, theme: &ThemeTokens) -> impl IntoElement {
    div()
        .text_size(px(15. * theme.scale))
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(theme.popover_foreground)
        .child(title.into())
}

fn name_field(label: &str, theme: &ThemeTokens, input: Entity<ZnTextInput>) -> impl IntoElement {
    div()
        .flex()
        .flex_col()
        .gap(px(5.))
        .w_full()
        .child(
            div()
                .text_size(px(11.5 * theme.scale))
                .font_weight(FontWeight::MEDIUM)
                .text_color(theme.muted_foreground)
                .child(SharedString::from(label.to_owned())),
        )
        .child(input)
}

fn chip(
    id: (&'static str, usize),
    label: String,
    active: bool,
    theme: &ThemeTokens,
    hover_border: Hsla,
    on_click: impl Fn(&gpui::ClickEvent, &mut Window, &mut gpui::App) + 'static,
) -> AnyElement {
    div()
        .id(id)
        .flex()
        .h(px(crate::grow(theme.scale, 24.)))
        .items_center()
        .rounded(px(theme.radius_sm))
        .border_1()
        .px(px(8.))
        .cursor_pointer()
        .when(active, |d| {
            d.bg(theme.primary_tint).border_color(theme.primary_line)
        })
        .when(!active, |d| {
            d.bg(theme.background)
                .border_color(theme.border)
                .hover(move |s| s.border_color(hover_border))
        })
        .on_click(on_click)
        .child(
            div()
                .max_w(px(crate::grow(theme.scale, 190.)))
                .overflow_hidden()
                .whitespace_nowrap()
                .text_ellipsis()
                .text_size(px(11.5 * theme.scale))
                .font_weight(if active {
                    FontWeight::MEDIUM
                } else {
                    FontWeight::NORMAL
                })
                .text_color(if active {
                    theme.primary_deep
                } else {
                    theme.secondary_foreground
                })
                .child(label),
        )
        .into_any_element()
}

fn swatch_chip(
    id: (&'static str, usize),
    hex: &str,
    label: &str,
    active: bool,
    theme: &ThemeTokens,
    hover_border: Hsla,
    on_click: impl Fn(&gpui::ClickEvent, &mut Window, &mut gpui::App) + 'static,
) -> AnyElement {
    let dot_color = parse_hex_color(hex).unwrap_or(theme.muted_foreground);
    div()
        .id(id)
        .flex()
        .h(px(crate::grow(theme.scale, 24.)))
        .items_center()
        .gap(px(5.))
        .rounded(px(theme.radius_sm))
        .border_1()
        .px(px(7.))
        .cursor_pointer()
        .when(active, |d| {
            d.bg(theme.primary_tint).border_color(theme.primary_line)
        })
        .when(!active, |d| {
            d.bg(theme.background)
                .border_color(theme.border)
                .hover(move |s| s.border_color(hover_border))
        })
        .on_click(on_click)
        .child(
            div()
                .size(px(11.))
                .flex_none()
                .rounded_full()
                .border_1()
                .border_color(with_alpha(theme.foreground, 0.2))
                .bg(dot_color),
        )
        .child(
            div()
                .text_size(px(11. * theme.scale))
                .font_weight(if active {
                    FontWeight::MEDIUM
                } else {
                    FontWeight::NORMAL
                })
                .text_color(if active {
                    theme.primary_deep
                } else {
                    theme.secondary_foreground
                })
                .child(SharedString::from(label.to_owned())),
        )
        .into_any_element()
}

fn toggle_row(
    id: &'static str,
    label: impl Into<SharedString>,
    checked: bool,
    theme: &ThemeTokens,
    on_click: impl Fn(&gpui::ClickEvent, &mut Window, &mut gpui::App) + 'static,
) -> impl IntoElement {
    div()
        .flex()
        .items_center()
        .justify_between()
        .gap(px(10.))
        .child(
            div()
                .text_size(px(12. * theme.scale))
                .text_color(theme.popover_foreground)
                .child(label.into()),
        )
        .child(toggle_switch(id, checked, theme).on_click(on_click))
}

fn scroll_box(
    id: (&'static str, usize),
    max_height: f32,
    children: Vec<AnyElement>,
) -> impl IntoElement {
    let mut boxed = div()
        .id(id)
        .occlude()
        .flex()
        .flex_wrap()
        .gap(px(4.))
        .w_full()
        .max_h(px(max_height))
        .overflow_y_scroll();
    for child in children {
        boxed = boxed.child(child);
    }
    boxed
}

fn section_label(text: impl Into<SharedString>, theme: &ThemeTokens) -> AnyElement {
    div()
        .w_full()
        .pt(px(4.))
        .text_size(px(10. * theme.scale))
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(theme.muted_foreground)
        .child(text.into())
        .into_any_element()
}

fn field_group_category(id: &str) -> u8 {
    match id.to_ascii_lowercase().as_str() {
        "annotationtype" | "annotationcolor" | "annotationauthor" => 1,
        "attachmentstoragetype" | "attachmentlastread" => 2,
        "annotationcount" | "attachmentcount" | "notecount" | "tagcount" => 3,
        _ => 0,
    }
}

/// Result level segmented control shown at the top of the Advanced Search window.
fn result_level_selector(
    active: ResultLevel,
    theme: &ThemeTokens,
    hover_bg: Hsla,
    cx: &mut Context<OverlayHostView>,
) -> AnyElement {
    let mut bar = div()
        .flex()
        .items_center()
        .gap(px(2.))
        .w_full()
        .rounded(px(theme.radius_lg))
        .border_1()
        .border_color(theme.border_soft)
        .bg(theme.muted)
        .p(px(2.));
    for level in ResultLevel::ALL {
        let lvl = *level;
        let selected = active == lvl;
        bar = bar.child(
            div()
                .id(lvl.selector())
                .debug_selector(move || lvl.selector().into())
                .flex()
                .flex_1()
                .min_w_0()
                .h(px(crate::grow(theme.scale, 26.)))
                .items_center()
                .justify_center()
                .gap(px(5.))
                .rounded(px(theme.radius_md))
                .px(px(8.))
                .cursor_pointer()
                .when(selected, |d| {
                    d.bg(theme.background)
                        .border_1()
                        .border_color(theme.border)
                        .shadow(theme.sm_shadow())
                })
                .when(!selected, |d| d.hover(move |s| s.bg(hover_bg)))
                .on_click(cx.listener(move |this, _, _, cx| {
                    if this.advanced_search.result_level != lvl {
                        this.advanced_search.result_level = lvl;
                        this.advanced_search.refresh_preview(&this.state, cx);
                        cx.notify();
                    }
                }))
                .child(icon(
                    lvl.icon_name(),
                    12.,
                    if selected {
                        theme.primary
                    } else {
                        theme.muted_foreground
                    },
                ))
                .child(
                    div()
                        .min_w_0()
                        .overflow_hidden()
                        .whitespace_nowrap()
                        .text_ellipsis()
                        .text_size(px(11.5 * theme.scale))
                        .font_weight(if selected {
                            FontWeight::MEDIUM
                        } else {
                            FontWeight::NORMAL
                        })
                        .text_color(if selected {
                            theme.foreground
                        } else {
                            theme.muted_foreground
                        })
                        .child(lvl.label()),
                ),
        );
    }
    div()
        .flex()
        .flex_col()
        .gap(px(4.))
        .w_full()
        .child(
            div()
                .text_size(px(11. * theme.scale))
                .font_weight(FontWeight::MEDIUM)
                .text_color(theme.muted_foreground)
                .child(zn_ui_theme::tr(zn_i18n::MsgId::AdvSearchSearchFor)),
        )
        .child(bar)
        .into_any_element()
}

/// The field picker of one row: base fields grouped clearly (Item fields, Annotations,
/// Attachments, Counts), then every remaining schema field under "More fields".
fn field_picker(
    st: &AdvancedSearchState,
    row_id: u64,
    theme: &ThemeTokens,
    hover_border: Hsla,
    cx: &mut Context<OverlayHostView>,
) -> AnyElement {
    let current = st
        .root_group
        .find_row(row_id)
        .map(|r| r.field.clone())
        .unwrap_or_default();
    let rid = row_id as usize;

    let mut groups: [Vec<(usize, &saved_search_full::FieldDef)>; 4] = Default::default();
    for (fidx, field) in saved_search_full::base_fields().iter().enumerate() {
        let cat = field_group_category(&field.id) as usize;
        groups[cat].push((fidx, field));
    }

    let section_titles = [
        zn_i18n::MsgId::AdvSearchSecItemFields,
        zn_i18n::MsgId::ReaderTabAnnotations,
        zn_i18n::MsgId::ItemPaneSecAttachments,
        zn_i18n::MsgId::AdvSearchSecCounts,
    ];
    let mut block = div().flex().flex_col().gap(px(4.)).w_full();
    for (cat, title) in section_titles.iter().enumerate() {
        if groups[cat].is_empty() {
            continue;
        }
        if cat > 0 {
            block = block.child(section_label(zn_ui_theme::tr(*title), theme));
        }
        let mut wrap = div().flex().flex_wrap().gap(px(4.)).w_full();
        for &(fidx, field) in &groups[cat] {
            let active = current.eq_ignore_ascii_case(&field.id);
            let id = field.id.clone();
            wrap = wrap.child(chip(
                ("ss-fpick", (rid << 8) | fidx),
                saved_search_full::field_label(&field.id),
                active,
                theme,
                hover_border,
                cx.listener(move |this, _, _, cx| {
                    pick_field(this, row_id, id.clone(), cx);
                }),
            ));
        }
        block = block.child(wrap);
    }

    let more_open = st.more_fields_open;
    block = block.child(
        div()
            .id(("ss-more-fields", rid))
            .flex()
            .h(px(crate::grow(theme.scale, 22.)))
            .items_center()
            .gap(px(4.))
            .rounded(px(theme.radius_sm))
            .px(px(6.))
            .mt(px(2.))
            .cursor_pointer()
            .hover(move |s| s.bg(with_alpha(theme.foreground, 0.05)))
            .on_click(cx.listener(|this, _, _, cx| {
                this.advanced_search.more_fields_open = !this.advanced_search.more_fields_open;
                cx.notify();
            }))
            .child(icon("chevron-down", 11., theme.muted_foreground))
            .child(
                div()
                    .text_size(px(11. * theme.scale))
                    .text_color(theme.muted_foreground)
                    .child(if more_open {
                        zn_ui_theme::tr(zn_i18n::MsgId::AdvSearchFewerFields)
                    } else {
                        zn_ui_theme::tr(zn_i18n::MsgId::AdvSearchMoreFields)
                    }),
            ),
    );

    if more_open {
        let mut more: Vec<AnyElement> = Vec::new();
        for (fidx, field) in saved_search_full::more_fields().iter().enumerate() {
            let active = current.eq_ignore_ascii_case(&field.id);
            let id = field.id.clone();
            more.push(chip(
                ("ss-mpick", (rid << 10) | fidx),
                saved_search_full::field_label(&field.id),
                active,
                theme,
                hover_border,
                cx.listener(move |this, _, _, cx| {
                    pick_field(this, row_id, id.clone(), cx);
                }),
            ));
        }
        block = block.child(scroll_box(("ss-more-fields-list", rid), 130., more));
    }
    block.into_any_element()
}

/// The operator picker of one row: only the operators its kind of field accepts.
fn operator_picker(
    st: &AdvancedSearchState,
    row_id: u64,
    theme: &ThemeTokens,
    hover_border: Hsla,
    cx: &mut Context<OverlayHostView>,
) -> AnyElement {
    let Some(row) = st.root_group.find_row(row_id) else {
        return div().into_any_element();
    };
    let rid = row_id as usize;
    let mut chips = div().flex().flex_wrap().gap(px(4.)).w_full();
    for (oidx, operator) in saved_search_full::operators_for(&row.field)
        .iter()
        .copied()
        .enumerate()
    {
        let active = row.operator == operator.as_str();
        chips = chips.child(chip(
            ("ss-opick", (rid << 4) | oidx),
            saved_search_full::operator_label(operator.as_str()).to_string(),
            active,
            theme,
            hover_border,
            cx.listener(move |this, _, _, cx| {
                pick_operator(this, row_id, operator, cx);
            }),
        ));
    }
    chips.into_any_element()
}

/// Typed value controls for a row (pickers, color swatches, and per-kind hints), below the value box.
fn typed_controls(
    st: &AdvancedSearchState,
    row_id: u64,
    state: &Entity<AppState>,
    theme: &ThemeTokens,
    hover_border: Hsla,
    cx: &mut Context<OverlayHostView>,
) -> Option<AnyElement> {
    let row = st.root_group.find_row(row_id)?;
    if is_valueless_operator(&row.operator) {
        return None;
    }
    let rid = row_id as usize;
    let kind = saved_search_full::field_kind(&row.field);
    let operator = saved_search_full::canonical_operator(&row.operator);
    let current = row.input.read(cx).text().to_owned();

    if matches!(
        kind,
        saved_search_full::FieldKind::Date
            | saved_search_full::FieldKind::Datetime
            | saved_search_full::FieldKind::AttachmentLastRead
    ) && operator == Some(saved_search_full::Operator::IsInTheLast)
    {
        let (n, unit_now) = saved_search_full::parse_period(&current);
        let mut chips = div().flex().flex_wrap().items_center().gap(px(4.)).w_full();
        for (uidx, unit) in saved_search_full::PERIOD_UNITS.iter().copied().enumerate() {
            let active = unit_now == unit;
            let value = if n.is_empty() {
                String::new()
            } else {
                saved_search_full::period_value(&n, unit)
            };
            chips = chips.child(chip(
                ("ss-unit", (rid << 3) | uidx),
                saved_search_full::period_unit_chip_label(unit).to_string(),
                active,
                theme,
                hover_border,
                cx.listener(move |this, _, _, cx| {
                    set_row_value(this, row_id, value.clone(), cx);
                }),
            ));
        }
        return Some(chips.into_any_element());
    }

    if kind == saved_search_full::FieldKind::AnnotationColor {
        let mut swatches = div().flex().flex_wrap().items_center().gap(px(4.)).w_full();
        for (cidx, (hex, label_id)) in ANNOTATION_COLORS.iter().copied().enumerate() {
            let active = current.trim().eq_ignore_ascii_case(hex);
            let value = hex.to_owned();
            let label = zn_ui_theme::tr(label_id);
            swatches = swatches.child(swatch_chip(
                ("ss-color", (rid << 4) | cidx),
                hex,
                label.as_ref(),
                active,
                theme,
                hover_border,
                cx.listener(move |this, _, _, cx| {
                    set_row_value(this, row_id, value.clone(), cx);
                }),
            ));
        }
        return Some(swatches.into_any_element());
    }

    let items: Vec<(String, String)> = match kind {
        saved_search_full::FieldKind::ItemType => saved_search_full::item_types(),
        saved_search_full::FieldKind::FileType => saved_search_full::file_types()
            .into_iter()
            .map(|(id, label)| (id.to_owned(), label.to_string()))
            .collect(),
        saved_search_full::FieldKind::AnnotationType => ANNOTATION_TYPES
            .iter()
            .map(|(id, label)| ((*id).to_owned(), zn_ui_theme::tr(*label).to_string()))
            .collect(),
        saved_search_full::FieldKind::AttachmentStorageType => STORAGE_TYPES
            .iter()
            .map(|(id, label)| ((*id).to_owned(), zn_ui_theme::tr(*label).to_string()))
            .collect(),
        saved_search_full::FieldKind::Collection => {
            let app = state.read(cx);
            flat_collections(&app.collections)
        }
        saved_search_full::FieldKind::Tag => tag_suggestions(state, cx, &current),
        _ => return None,
    };
    if items.is_empty() {
        return None;
    }
    let mut picked: Vec<AnyElement> = Vec::new();
    for (vindex, (value, label)) in items.into_iter().enumerate() {
        let active = current.eq_ignore_ascii_case(&value);
        picked.push(chip(
            ("ss-value", (rid << 10) | vindex),
            label,
            active,
            theme,
            hover_border,
            cx.listener(move |this, _, _, cx| {
                set_row_value(this, row_id, value.clone(), cx);
            }),
        ));
    }
    Some(scroll_box(("ss-typed-values", rid), 120., picked).into_any_element())
}

/// Collections flattened depth-first with their nesting, for the collection picker.
fn flat_collections(collections: &[Collection]) -> Vec<(String, String)> {
    use std::collections::HashMap as Map;
    let parents: Map<&str, Option<&str>> = collections
        .iter()
        .map(|c| (c.key.as_str(), c.parent_key.as_deref()))
        .collect();
    let depth = |key: &str| {
        let mut level = 0usize;
        let mut cur = parents.get(key).copied().flatten();
        while let Some(p) = cur {
            level += 1;
            if level > 32 {
                break;
            }
            cur = parents.get(p).copied().flatten();
        }
        level
    };
    collections
        .iter()
        .map(|c| {
            let d = depth(&c.key);
            (c.key.clone(), format!("{}{}", "· ".repeat(d), c.name))
        })
        .collect()
}

/// Tags whose name contains the typed text (at most six suggestions).
fn tag_suggestions(
    state: &Entity<AppState>,
    cx: &Context<OverlayHostView>,
    current: &str,
) -> Vec<(String, String)> {
    let needle = current.trim().to_lowercase();
    if needle.is_empty() {
        return Vec::new();
    }
    state
        .read(cx)
        .tags
        .iter()
        .map(|t| t.tag.clone())
        .filter(|tag| tag.to_lowercase().contains(&needle) && !tag.eq_ignore_ascii_case(current))
        .take(6)
        .map(|tag| (tag.clone(), tag))
        .collect()
}

fn match_toggle(
    group_id: u64,
    is_root: bool,
    match_all: bool,
    theme: &ThemeTokens,
    hover_bg: Hsla,
    cx: &mut Context<OverlayHostView>,
) -> AnyElement {
    let gid = group_id as usize;
    let all_base = if is_root {
        div().id("ss-match-all")
    } else {
        div().id(("ss-group-match-all", gid))
    };
    let all_btn = all_base
        .flex()
        .h(px(crate::grow(theme.scale, 22.)))
        .items_center()
        .rounded(px(theme.radius_sm))
        .px(px(8.))
        .cursor_pointer()
        .when(match_all, |d| {
            d.bg(theme.background).shadow(theme.sm_shadow())
        })
        .when(!match_all, |d| d.hover(move |s| s.bg(hover_bg)))
        .on_click(cx.listener(move |this, _, _, cx| {
            if let Some(group) = this.advanced_search.root_group.find_group_mut(group_id) {
                group.match_all = true;
            }
            this.advanced_search.refresh_preview(&this.state, cx);
            cx.notify();
        }))
        .child(
            div()
                .text_size(px(11.5 * theme.scale))
                .font_weight(if match_all {
                    FontWeight::MEDIUM
                } else {
                    FontWeight::NORMAL
                })
                .text_color(theme.foreground)
                .child(zn_ui_theme::tr(zn_i18n::MsgId::AdvSearchMatchAll)),
        );

    let any_base = if is_root {
        div().id("ss-match-any")
    } else {
        div().id(("ss-group-match-any", gid))
    };
    let any_btn = any_base
        .flex()
        .h(px(crate::grow(theme.scale, 22.)))
        .items_center()
        .rounded(px(theme.radius_sm))
        .px(px(8.))
        .cursor_pointer()
        .when(!match_all, |d| {
            d.bg(theme.background).shadow(theme.sm_shadow())
        })
        .when(match_all, |d| d.hover(move |s| s.bg(hover_bg)))
        .on_click(cx.listener(move |this, _, _, cx| {
            if let Some(group) = this.advanced_search.root_group.find_group_mut(group_id) {
                group.match_all = false;
            }
            this.advanced_search.refresh_preview(&this.state, cx);
            cx.notify();
        }))
        .child(
            div()
                .text_size(px(11.5 * theme.scale))
                .font_weight(if !match_all {
                    FontWeight::MEDIUM
                } else {
                    FontWeight::NORMAL
                })
                .text_color(theme.foreground)
                .child(zn_ui_theme::tr(zn_i18n::MsgId::AdvSearchMatchAny)),
        );

    div()
        .flex()
        .items_center()
        .gap(px(2.))
        .rounded(px(theme.radius_md))
        .bg(theme.muted)
        .p(px(2.))
        .child(all_btn)
        .child(any_btn)
        .into_any_element()
}

fn render_leaf_row(
    st: &AdvancedSearchState,
    row: &Row,
    total_leaves: usize,
    state: &Entity<AppState>,
    theme: &ThemeTokens,
    hover_bg: Hsla,
    hover_border: Hsla,
    cx: &mut Context<OverlayHostView>,
) -> AnyElement {
    let row_id = row.id;
    let rid = row_id as usize;
    let field_open = st.expanded_picker == Some((row_id, true));
    let op_open = st.expanded_picker == Some((row_id, false));
    let valueless = is_valueless_operator(&row.operator);
    let kind = saved_search_full::field_kind(&row.field);

    let mut row_block = div()
        .flex()
        .flex_col()
        .gap(px(6.))
        .rounded(px(theme.radius_lg))
        .border_1()
        .border_color(theme.border)
        .bg(theme.muted)
        .p(px(7.));

    let mut field_wrap = div().relative().flex_none().child(
        div()
            .id(("ss-row-field-btn", rid))
            .flex()
            .h(px(crate::grow(theme.scale, 30.)))
            .w(px(crate::grow(theme.scale, 130.)))
            .flex_none()
            .items_center()
            .justify_between()
            .gap(px(4.))
            .rounded(px(theme.radius_md))
            .border_1()
            .px(px(8.))
            .cursor_pointer()
            .when(field_open, |d| {
                d.bg(theme.primary_tint).border_color(theme.primary_line)
            })
            .when(!field_open, |d| {
                d.bg(theme.background)
                    .border_color(theme.input)
                    .hover(move |s| s.border_color(hover_border))
            })
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_click(cx.listener(move |this, _, _, cx| {
                this.advanced_search.expanded_picker =
                    if this.advanced_search.expanded_picker == Some((row_id, true)) {
                        None
                    } else {
                        Some((row_id, true))
                    };
                cx.notify();
            }))
            .child(
                div()
                    .min_w_0()
                    .overflow_hidden()
                    .whitespace_nowrap()
                    .text_ellipsis()
                    .text_size(px(12. * theme.scale))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(theme.foreground)
                    .child(saved_search_full::field_label(&row.field)),
            )
            .child(icon("chevron-down", 12., theme.muted_foreground)),
    );
    if field_open {
        let picker = field_picker(st, row_id, theme, hover_border, cx);
        let popover = div()
            .occlude()
            .w(px(crate::grow(theme.scale, 320.)))
            .rounded(px(theme.radius_lg))
            .border_1()
            .border_color(theme.border)
            .bg(theme.popover)
            .shadow(theme.raised_shadow())
            .p(px(8.))
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .child(picker);
        field_wrap = field_wrap.child(
            div().absolute().top_full().left_0().mt(px(4.)).child(
                deferred(
                    anchored()
                        .anchor(Anchor::TopLeft)
                        .snap_to_window_with_margin(px(8.))
                        .child(popover),
                )
                .with_priority(1),
            ),
        );
    }

    let mut op_wrap = div().relative().flex_none().child(
        div()
            .id(("ss-row-op-btn", rid))
            .flex()
            .h(px(crate::grow(theme.scale, 30.)))
            .w(px(crate::grow(theme.scale, 126.)))
            .flex_none()
            .items_center()
            .justify_between()
            .gap(px(4.))
            .rounded(px(theme.radius_md))
            .border_1()
            .px(px(8.))
            .cursor_pointer()
            .when(op_open, |d| {
                d.bg(theme.primary_tint).border_color(theme.primary_line)
            })
            .when(!op_open, |d| {
                d.bg(theme.background)
                    .border_color(theme.input)
                    .hover(move |s| s.border_color(hover_border))
            })
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_click(cx.listener(move |this, _, _, cx| {
                this.advanced_search.expanded_picker =
                    if this.advanced_search.expanded_picker == Some((row_id, false)) {
                        None
                    } else {
                        Some((row_id, false))
                    };
                cx.notify();
            }))
            .child(
                div()
                    .min_w_0()
                    .overflow_hidden()
                    .whitespace_nowrap()
                    .text_ellipsis()
                    .text_size(px(12. * theme.scale))
                    .text_color(theme.foreground)
                    .child(saved_search_full::operator_label(&row.operator).to_string()),
            )
            .child(icon("chevron-down", 12., theme.muted_foreground)),
    );
    if op_open {
        let picker = operator_picker(st, row_id, theme, hover_border, cx);
        let popover = div()
            .occlude()
            .w(px(crate::grow(theme.scale, 230.)))
            .rounded(px(theme.radius_lg))
            .border_1()
            .border_color(theme.border)
            .bg(theme.popover)
            .shadow(theme.raised_shadow())
            .p(px(8.))
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .child(picker);
        op_wrap = op_wrap.child(
            div().absolute().top_full().left_0().mt(px(4.)).child(
                deferred(
                    anchored()
                        .anchor(Anchor::TopLeft)
                        .snap_to_window_with_margin(px(8.))
                        .child(popover),
                )
                .with_priority(1),
            ),
        );
    }

    let value_slot: AnyElement = if valueless {
        div()
            .flex()
            .flex_1()
            .min_w_0()
            .h(px(crate::grow(theme.scale, 30.)))
            .items_center()
            .rounded(px(theme.radius_md))
            .border_1()
            .border_color(theme.border_soft)
            .bg(with_alpha(theme.background, 0.5))
            .px(px(9.))
            .child(
                div()
                    .text_size(px(11.5 * theme.scale))
                    .text_color(theme.muted_foreground)
                    .child(zn_ui_theme::tr(zn_i18n::MsgId::AdvSearchNoValueNeeded)),
            )
            .into_any_element()
    } else if kind == saved_search_full::FieldKind::AnnotationColor {
        let current = row.input.read(cx).text().to_owned();
        let preview_color = parse_hex_color(current.trim());
        let mut row_el = div()
            .flex()
            .flex_1()
            .min_w_0()
            .items_center()
            .gap(px(6.));
        if let Some(color) = preview_color {
            row_el = row_el.child(
                div()
                    .size(px(18.))
                    .flex_none()
                    .rounded(px(theme.radius_sm))
                    .border_1()
                    .border_color(with_alpha(theme.foreground, 0.2))
                    .bg(color),
            );
        }
        row_el
            .child(div().flex_1().min_w_0().child(row.input.clone()))
            .into_any_element()
    } else {
        div()
            .flex_1()
            .min_w_0()
            .child(row.input.clone())
            .into_any_element()
    };

    let controls = div()
        .flex()
        .items_center()
        .gap(px(6.))
        .w_full()
        .child(field_wrap)
        .child(op_wrap)
        .child(value_slot)
        .child(
            div()
                .id(("ss-row-rm", rid))
                .flex()
                .size(px(28.))
                .flex_none()
                .items_center()
                .justify_center()
                .rounded(px(theme.radius_md))
                .border_1()
                .border_color(theme.input)
                .bg(theme.background)
                .cursor_pointer()
                .hover(move |s| s.bg(hover_bg))
                .on_click(cx.listener(move |this, _, _, cx| {
                    remove_condition_row(this, row_id, cx);
                }))
                .child(icon(
                    "minus",
                    13.,
                    if total_leaves > 1 {
                        theme.foreground
                    } else {
                        theme.muted_foreground
                    },
                )),
        );

    row_block = row_block.child(controls);

    if let Some(extra) = typed_controls(st, row_id, state, theme, hover_border, cx) {
        row_block = row_block.child(extra);
    }

    row_block.into_any_element()
}

fn small_group_btn(
    id: (&'static str, usize),
    label: impl Into<SharedString>,
    icon_name: &'static str,
    theme: &ThemeTokens,
    hover_bg: Hsla,
    on_click: impl Fn(&gpui::ClickEvent, &mut Window, &mut gpui::App) + 'static,
) -> AnyElement {
    div()
        .id(id)
        .flex()
        .h(px(crate::grow(theme.scale, 24.)))
        .items_center()
        .gap(px(4.))
        .rounded(px(theme.radius_sm))
        .border_1()
        .border_color(theme.border)
        .bg(theme.background)
        .px(px(7.))
        .cursor_pointer()
        .hover(move |s| s.bg(hover_bg))
        .on_click(on_click)
        .child(icon(icon_name, 11., theme.muted_foreground))
        .child(
            div()
                .text_size(px(11. * theme.scale))
                .text_color(theme.secondary_foreground)
                .child(label.into()),
        )
        .into_any_element()
}

fn render_group(
    st: &AdvancedSearchState,
    group: &GroupState,
    depth: usize,
    total_leaves: usize,
    state: &Entity<AppState>,
    theme: &ThemeTokens,
    hover_bg: Hsla,
    hover_border: Hsla,
    cx: &mut Context<OverlayHostView>,
) -> AnyElement {
    let group_id = group.id;
    let gid = group_id as usize;
    let is_root = depth == 0;
    let can_nest = depth + 1 < MAX_GROUP_DEPTH;

    let mut body = div().flex().flex_col().gap(px(6.)).w_full();

    if !is_root {
        let header = div()
            .flex()
            .items_center()
            .justify_between()
            .gap(px(8.))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(6.))
                    .child(
                        div()
                            .text_size(px(11.5 * theme.scale))
                            .text_color(theme.popover_foreground)
                            .child(zn_ui_theme::tr(zn_i18n::MsgId::AdvSearchMatch)),
                    )
                    .child(match_toggle(group_id, false, group.match_all, theme, hover_bg, cx))
                    .child(
                        div()
                            .text_size(px(11.5 * theme.scale))
                            .text_color(theme.muted_foreground)
                            .child(zn_ui_theme::tr(zn_i18n::MsgId::AdvSearchOfFollowing)),
                    ),
            )
            .child(
                div()
                    .id(("ss-group-rm", gid))
                    .flex()
                    .size(px(22.))
                    .items_center()
                    .justify_center()
                    .rounded(px(theme.radius_sm))
                    .cursor_pointer()
                    .hover(move |s| s.bg(hover_bg))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        remove_child_group(this, group_id, cx);
                    }))
                    .child(icon("x", 12., theme.muted_foreground)),
            );
        body = body.child(header);
    }

    for child in &group.children {
        match child {
            NodeState::Leaf(row) => {
                body = body.child(render_leaf_row(
                    st,
                    row,
                    total_leaves,
                    state,
                    theme,
                    hover_bg,
                    hover_border,
                    cx,
                ));
            }
            NodeState::Group(sub) => {
                body = body.child(render_group(
                    st,
                    sub,
                    depth + 1,
                    total_leaves,
                    state,
                    theme,
                    hover_bg,
                    hover_border,
                    cx,
                ));
            }
        }
    }

    if !is_root {
        let mut actions = div().flex().items_center().gap(px(6.)).child(small_group_btn(
            ("ss-group-add-cond", gid),
            zn_ui_theme::tr(zn_i18n::MsgId::AdvSearchCondition),
            "plus",
            theme,
            hover_bg,
            cx.listener(move |this, _, _, cx| {
                add_condition_to_group(this, group_id, cx);
            }),
        ));
        if can_nest {
            actions = actions.child(small_group_btn(
                ("ss-group-add-group", gid),
                zn_ui_theme::tr(zn_i18n::MsgId::ToolbarGroup),
                "group",
                theme,
                hover_bg,
                cx.listener(move |this, _, _, cx| {
                    add_child_group(this, group_id, cx);
                }),
            ));
        }
        body = body.child(actions);
    }

    if is_root {
        body.into_any_element()
    } else {
        let rail_color = if group.match_all {
            theme.primary_line
        } else {
            with_alpha(theme.amber, 0.55)
        };
        let card_bg = if depth % 2 == 1 {
            theme.card
        } else {
            theme.background
        };
        div()
            .ml(px(if depth <= 4 { 14. } else { 6. }))
            .flex()
            .rounded(px(theme.radius_lg))
            .border_1()
            .border_color(theme.border)
            .bg(card_bg)
            .overflow_hidden()
            .child(div().w(px(3.)).flex_none().bg(rail_color))
            .child(div().flex_1().min_w_0().p(px(8.)).child(body))
            .into_any_element()
    }
}

fn results_block(
    st: &AdvancedSearchState,
    active_count: usize,
    is_simplified_preview: bool,
    theme: &ThemeTokens,
    hover_bg: Hsla,
    cx: &mut Context<OverlayHostView>,
) -> AnyElement {
    let headline = if st.preview_loading && st.preview.items.is_empty() {
        zn_ui_theme::tr(zn_i18n::MsgId::SettingsSearchingEllipsis).to_string()
    } else if let Some(error) = st.preview.error.as_deref() {
        error.to_owned()
    } else if active_count == 0 {
        zn_ui_theme::tr(zn_i18n::MsgId::AdvSearchEnterToSearch).to_string()
    } else if st.preview.total == 0 {
        st.result_level.count_label(0).to_string()
    } else if (st.preview.total as usize) > st.preview.items.len() {
        let base = st.result_level.count_label(st.preview.total);
        zn_ui_theme::tf(
            zn_i18n::MsgId::AdvSearchCountShowing,
            &[
                ("base", zn_i18n::Arg::Text(base.as_ref())),
                ("shown", zn_i18n::Arg::Int(st.preview.items.len() as i64)),
            ],
        )
        .to_string()
    } else {
        st.result_level.count_label(st.preview.total).to_string()
    };
    let failed = !st.preview_loading && st.preview.error.is_some();

    let mut rows = div()
        .id("ss-results")
        .occlude()
        .flex()
        .flex_col()
        .max_h(px(140.))
        .overflow_y_scroll()
        .when(st.preview_loading && !st.preview.items.is_empty(), |d| {
            d.opacity(0.55)
        });
    if st.preview_loading && st.preview.items.is_empty() {
        rows = rows.child(
            div()
                .p(px(6.))
                .child(zn_ui_theme::skeleton::list_rows(4, true, theme)),
        );
    } else {
        for (index, item) in st.preview.items.iter().enumerate() {
            let key = item.key.clone();
            let title = if item.title.trim().is_empty() {
                "(untitled)".to_owned()
            } else {
                item.title.clone()
            };
            let creators = item.creators_summary.clone();
            let year = item.year.map(|y| y.to_string()).unwrap_or_default();
            let icon_name = item_type_icon(&item.item_type);
            rows = rows.child(
                div()
                    .id(("ss-hit", index))
                    .flex()
                    .items_center()
                    .gap(px(6.))
                    .rounded(px(theme.radius_sm))
                    .px(px(4.))
                    .py(px(2.))
                    .cursor_pointer()
                    .hover(move |s| s.bg(hover_bg))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        open_result(this, key.clone(), cx);
                    }))
                    .child(icon(icon_name, 13., theme.muted_foreground))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .text_ellipsis()
                            .text_size(px(12.5 * theme.scale))
                            .text_color(theme.foreground)
                            .child(title),
                    )
                    .child(
                        div()
                            .max_w(px(crate::grow(theme.scale, 160.)))
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .text_ellipsis()
                            .text_size(px(11. * theme.scale))
                            .text_color(theme.muted_foreground)
                            .child(creators),
                    )
                    .child(
                        div()
                            .w(px(crate::grow(theme.scale, 36.)))
                            .text_size(px(11. * theme.scale))
                            .text_color(theme.muted_foreground)
                            .child(year),
                    ),
            );
        }
    }

    let mut header = div()
        .flex()
        .items_center()
        .justify_between()
        .gap(px(6.))
        .border_b_1()
        .border_color(theme.border)
        .px(px(8.))
        .py(px(4.))
        .child(
            div()
                .flex()
                .items_center()
                .gap(px(6.))
                .child(icon(
                    "search",
                    12.,
                    if failed {
                        theme.destructive
                    } else {
                        theme.muted_foreground
                    },
                ))
                .child(
                    div()
                        .text_size(px(11.5 * theme.scale))
                        .text_color(if failed {
                            theme.destructive
                        } else {
                            theme.muted_foreground
                        })
                        .child(headline),
                ),
        );
    if is_simplified_preview && active_count > 0 && !failed {
        header = header.child(
            div()
                .text_size(px(10.5 * theme.scale))
                .text_color(theme.muted_foreground)
                .child(zn_ui_theme::tr(zn_i18n::MsgId::AdvSearchPreviewTopItems)),
        );
    }

    div()
        .flex()
        .flex_col()
        .rounded(px(theme.radius_lg))
        .border_1()
        .border_color(theme.border)
        .w_full()
        .overflow_hidden()
        .child(header)
        .child(rows)
        .into_any_element()
}

/// Render the window. The overlay host calls this from its dialog arm.
pub fn render(
    st: &AdvancedSearchState,
    name_input: &Entity<ZnTextInput>,
    state: &Entity<AppState>,
    theme: &ThemeTokens,
    cx: &mut Context<OverlayHostView>,
) -> AnyElement {
    let hover_bg = with_alpha(theme.foreground, 0.05);
    let hover_border = with_alpha(theme.primary, 0.5);
    let is_edit = st.edit_key.is_some();
    let root_id = st.root_group.id;
    let draft = st.draft_tree(cx);
    let active_count = draft.active_leaves().len();
    let total_leaves = st.root_group.leaf_count();
    let is_simplified_preview =
        !st.root_group.is_flat() || st.result_level != ResultLevel::TopLevelItems;

    let level_bar = result_level_selector(st.result_level, theme, hover_bg, cx);

    let match_row = div()
        .flex()
        .items_center()
        .justify_between()
        .gap(px(8.))
        .child(
            div()
                .flex()
                .items_center()
                .gap(px(8.))
                .child(
                    div()
                        .text_size(px(12.5 * theme.scale))
                        .text_color(theme.popover_foreground)
                        .child(zn_ui_theme::tr(zn_i18n::MsgId::AdvSearchMatch)),
                )
                .child(match_toggle(
                    root_id,
                    true,
                    st.root_group.match_all,
                    theme,
                    hover_bg,
                    cx,
                ))
                .child(
                    div()
                        .text_size(px(12.5 * theme.scale))
                        .text_color(theme.muted_foreground)
                        .child(zn_ui_theme::tr(zn_i18n::MsgId::AdvSearchOfFollowingConds)),
                ),
        )
        .child(
            div()
                .flex()
                .items_center()
                .gap(px(5.))
                .rounded_full()
                .border_1()
                .border_color(if active_count > 0 {
                    theme.primary_line
                } else {
                    theme.border_soft
                })
                .bg(if active_count > 0 {
                    theme.primary_tint
                } else {
                    theme.muted
                })
                .px(px(9.))
                .py(px(2.))
                .child(icon(
                    "search",
                    11.,
                    if active_count > 0 {
                        theme.primary
                    } else {
                        theme.muted_foreground
                    },
                ))
                .child(
                    div()
                        .text_size(px(11. * theme.scale))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(if active_count > 0 {
                            theme.primary_deep
                        } else {
                            theme.muted_foreground
                        })
                        .whitespace_nowrap()
                        .child(if active_count == 0 {
                            zn_ui_theme::tr(zn_i18n::MsgId::AdvSearchEnterToPreview)
                        } else if st.preview_loading && st.preview.items.is_empty() {
                            zn_ui_theme::tr(zn_i18n::MsgId::SettingsSearchingEllipsis)
                        } else {
                            st.result_level.matching_label(st.preview.total)
                        }),
                ),
        );

    let rows_list = div()
        .id("ss-rows-scroll")
        .occlude()
        .flex()
        .flex_col()
        .gap(px(6.))
        .max_h(px(260.))
        .overflow_y_scroll()
        .child(render_group(
            st,
            &st.root_group,
            0,
            total_leaves,
            state,
            theme,
            hover_bg,
            hover_border,
            cx,
        ));

    let options_block = div()
        .flex()
        .gap(px(18.))
        .w_full()
        .child(
            div()
                .flex()
                .flex_col()
                .gap(px(6.))
                .flex_1()
                .child(toggle_row(
                    "ss-opt-parents",
                    zn_ui_theme::tr(zn_i18n::MsgId::AdvSearchOptParents),
                    st.options.include_parents_and_children,
                    theme,
                    cx.listener(|this, _, _, cx| {
                        this.advanced_search.options.include_parents_and_children =
                            !this.advanced_search.options.include_parents_and_children;
                        this.advanced_search.refresh_preview(&this.state, cx);
                        cx.notify();
                    }),
                ))
                .child(toggle_row(
                    "ss-opt-top",
                    zn_ui_theme::tr(zn_i18n::MsgId::AdvSearchOptTopOnly),
                    st.options.top_level_only,
                    theme,
                    cx.listener(|this, _, _, cx| {
                        this.advanced_search.options.top_level_only =
                            !this.advanced_search.options.top_level_only;
                        this.advanced_search.refresh_preview(&this.state, cx);
                        cx.notify();
                    }),
                )),
        )
        .child(
            div()
                .flex()
                .flex_col()
                .gap(px(6.))
                .flex_1()
                .min_w_0()
                .child(toggle_row(
                    "ss-opt-subcollections",
                    zn_ui_theme::tr(zn_i18n::MsgId::AdvSearchOptSubcols),
                    st.options.search_subcollections,
                    theme,
                    cx.listener(|this, _, _, cx| {
                        this.advanced_search.options.search_subcollections =
                            !this.advanced_search.options.search_subcollections;
                        this.advanced_search.refresh_preview(&this.state, cx);
                        cx.notify();
                    }),
                ))
                .child(toggle_row(
                    "ss-opt-trash",
                    zn_ui_theme::tr(zn_i18n::MsgId::AdvSearchOptTrash),
                    st.options.include_trash,
                    theme,
                    cx.listener(|this, _, _, cx| {
                        this.advanced_search.options.include_trash =
                            !this.advanced_search.options.include_trash;
                        this.advanced_search.refresh_preview(&this.state, cx);
                        cx.notify();
                    }),
                )),
        );

    let results = results_block(st, active_count, is_simplified_preview, theme, hover_bg, cx);
    let show_name = st.show_name_field();
    let has_active_adv = state.read(cx).active_advanced_search.is_some();

    let add_btns = div()
        .flex()
        .flex_wrap()
        .items_center()
        .gap(px(6.))
        .child(
            button(
                "dialog-ss-add-cond",
                zn_ui_theme::tr(zn_i18n::MsgId::AdvSearchAddCond),
                Some("plus"),
                ButtonVariant::Outline,
                28.,
                theme,
            )
            .debug_selector(|| "dialog-ss-add-cond".into())
            .on_click(cx.listener(move |this, _, _, cx| {
                add_condition_to_group(this, root_id, cx);
            })),
        )
        .child(
            button(
                "dialog-ss-add-group",
                zn_ui_theme::tr(zn_i18n::MsgId::AdvSearchAddGroup),
                Some("group"),
                ButtonVariant::Outline,
                28.,
                theme,
            )
            .debug_selector(|| "dialog-ss-add-group".into())
            .on_click(cx.listener(move |this, _, _, cx| {
                add_child_group(this, root_id, cx);
            })),
        );

    let mut left_btns = div().flex().items_center().gap(px(6.));
    if is_edit {
        left_btns = left_btns.child(
            button(
                "dialog-ss-run",
                zn_ui_theme::tr(zn_i18n::MsgId::CommonSearch),
                Some("search"),
                ButtonVariant::Outline,
                30.,
                theme,
            )
            .debug_selector(|| "dialog-ss-run".into())
            .on_click(cx.listener(|this, _, _, cx| {
                this.advanced_search.run(&this.state, cx);
            })),
        );
    } else if has_active_adv {
        left_btns = left_btns.child(
            button(
                "dialog-ss-reset",
                zn_ui_theme::tr(zn_i18n::MsgId::CommonReset),
                Some("rotate-ccw"),
                ButtonVariant::Outline,
                30.,
                theme,
            )
            .debug_selector(|| "dialog-ss-reset".into())
            .on_click(cx.listener(|this, _, _, cx| {
                this.advanced_search.result_level = ResultLevel::TopLevelItems;
                this.advanced_search.options = SavedSearchOptions::default();
                this.advanced_search.expanded_picker = None;
                this.advanced_search.more_fields_open = false;
                load_draft(&mut this.advanced_search, &DraftGroup::blank_default(), cx);
                this.advanced_search.refresh_preview(&this.state, cx);
                cx.notify();
            })),
        );
    }

    // The buttons that end the dialog go to a second line when they do not all fit in one.
    let mut footer = div()
        .mt(px(4.))
        .flex()
        .flex_wrap()
        .items_center()
        .justify_between()
        .gap(px(8.))
        .child(left_btns);

    let mut right_btns = div().flex().flex_wrap().flex_grow(1.).justify_end().items_center().gap(px(8.)).child(
        button(
            "dialog-ss-cancel",
            zn_ui_theme::tr(zn_i18n::MsgId::CommonCancel),
            None,
            ButtonVariant::Outline,
            30.,
            theme,
        )
        .debug_selector(|| "dialog-ss-cancel".into())
        .on_click(cx.listener(|this, _, _, cx| this.close_dialog(cx))),
    );

    if is_edit {
        right_btns = right_btns
            .child(
                button(
                    "dialog-ss-save-new",
                    zn_ui_theme::tr(zn_i18n::MsgId::AdvSearchSaveAsNew),
                    Some("save"),
                    ButtonVariant::Outline,
                    30.,
                    theme,
                )
                .debug_selector(|| "dialog-ss-save-new".into())
                .on_click(cx.listener(|this, _, _, cx| {
                    let draft = this.advanced_search.draft_tree(cx);
                    let conditions = draft.active_leaves();
                    let match_all = this.advanced_search.root_group.match_all;
                    let options = this.advanced_search.options;
                    let text = this.dialog_input.read(cx).text().trim().to_owned();
                    let name = if text.is_empty() {
                        this.advanced_search.suggested_name(cx)
                    } else {
                        text
                    };
                    let _ = (
                        this.advanced_search.result_level,
                        draft.prune_active().map(|g| g.to_json()),
                    );
                    this.state.update(cx, |st, cx| {
                        st.open_dialog = None;
                        st.save_saved_search_with_options(
                            None, &name, match_all, conditions, options, cx,
                        );
                    });
                })),
            )
            .child(
                button(
                    "dialog-ss-create",
                    zn_ui_theme::tr(zn_i18n::MsgId::AdvSearchSaveChanges),
                    Some("save"),
                    ButtonVariant::Primary,
                    30.,
                    theme,
                )
                .debug_selector(|| "dialog-ss-create".into())
                .on_click(cx.listener(|this, _, _, cx| {
                    let text = this.dialog_input.read(cx).text().trim().to_owned();
                    this.advanced_search.save(&text, &this.state, cx);
                })),
            );
    } else if st.save_prompt_open {
        right_btns = right_btns
            .child(
                button(
                    "dialog-ss-run",
                    zn_ui_theme::tr(zn_i18n::MsgId::CommonSearch),
                    Some("search"),
                    ButtonVariant::Outline,
                    30.,
                    theme,
                )
                .debug_selector(|| "dialog-ss-run".into())
                .on_click(cx.listener(|this, _, _, cx| {
                    this.advanced_search.run(&this.state, cx);
                })),
            )
            .child(
                button(
                    "dialog-ss-create",
                    zn_ui_theme::tr(zn_i18n::MsgId::AdvSearchSaveSearch),
                    Some("save"),
                    ButtonVariant::Primary,
                    30.,
                    theme,
                )
                .debug_selector(|| "dialog-ss-create".into())
                .on_click(cx.listener(|this, _, _, cx| {
                    let text = this.dialog_input.read(cx).text().trim().to_owned();
                    this.advanced_search.save(&text, &this.state, cx);
                })),
            );
    } else {
        right_btns = right_btns
            .child(
                button(
                    "dialog-ss-save-toggle",
                    zn_ui_theme::tr(zn_i18n::MsgId::AdvSearchSaveSearchEllipsis),
                    Some("save"),
                    ButtonVariant::Outline,
                    30.,
                    theme,
                )
                .debug_selector(|| "dialog-ss-save-toggle".into())
                .on_click(cx.listener(|this, _, _, cx| {
                    this.advanced_search.save_prompt_open = true;
                    this.needs_input_focus = true;
                    cx.notify();
                })),
            )
            .child(
                button(
                    "dialog-ss-run",
                    zn_ui_theme::tr(zn_i18n::MsgId::CommonSearch),
                    Some("search"),
                    ButtonVariant::Primary,
                    30.,
                    theme,
                )
                .debug_selector(|| "dialog-ss-run".into())
                .on_click(cx.listener(|this, _, _, cx| {
                    this.advanced_search.run(&this.state, cx);
                })),
            );
    }

    footer = footer.child(right_btns);

    let mut content = div()
        .flex()
        .flex_col()
        .gap(px(10.))
        .w_full()
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(|this, _, _, cx| {
                if this.advanced_search.expanded_picker.take().is_some() {
                    cx.notify();
                }
            }),
        )
        .child(dialog_title(
            if is_edit {
                zn_ui_theme::tr(zn_i18n::MsgId::DialogA11yEditSavedSearch)
            } else {
                zn_ui_theme::tr(zn_i18n::MsgId::DialogA11yAdvancedSearch)
            },
            theme,
        ));

    if show_name {
        content = content.child(name_field(
            zn_ui_theme::tr(zn_i18n::MsgId::ItemPanePlaceholderName).as_ref(),
            theme,
            name_input.clone(),
        ));
    }

    content
        .child(level_bar)
        .child(match_row)
        .child(rows_list)
        .child(add_btns)
        .child(options_block)
        .child(results)
        .child(footer)
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::{TestAppContext, point, size};

    /// Opens Advanced Search with one condition on the title.
    fn with_one_condition(
        cx: &mut TestAppContext,
        test: impl FnOnce(&mut OverlayHostView, u64, Entity<ZnTextInput>, &mut Context<OverlayHostView>),
    ) {
        cx.update(|cx| cx.set_global(ThemeTokens::default()));
        let state = cx.new(|_| AppState::open(None, true).expect("demo library"));
        let (overlay, vcx) = cx.add_window_view(|_, cx| OverlayHostView::new(state.clone(), cx));
        state.update(vcx, |st, cx| {
            st.open_dialog = Some(zn_ui_state::ActiveDialog::SavedSearchBuilder);
            cx.notify();
        });
        vcx.run_until_parked();
        let view = overlay.clone();
        vcx.draw(point(px(0.), px(0.)), size(px(1200.), px(860.)), move |_, _| view.into_element());
        overlay.update(vcx, |this, cx| {
            let row = this.advanced_search.root_group.first_row().expect("the first condition");
            let (id, input) = (row.id, row.input.clone());
            test(this, id, input, cx);
        });
    }

    #[gpui::test]
    fn another_operator_keeps_the_value(cx: &mut TestAppContext) {
        with_one_condition(cx, |this, id, input, cx| {
            input.update(cx, |input, cx| input.set_text("quiet rooms", cx));
            for (operator, searched) in [
                (saved_search_full::Operator::Is, "quiet rooms"),
                (saved_search_full::Operator::IsNot, "quiet rooms"),
                (saved_search_full::Operator::IsEmpty, ""),
                (saved_search_full::Operator::Contains, "quiet rooms"),
            ] {
                pick_operator(this, id, operator, cx);
                let expected = leaf("title", operator.as_str(), searched);
                assert_eq!(this.advanced_search.draft_tree(cx).children, [expected]);
            }
        });
    }

    #[gpui::test]
    fn a_date_and_a_period_do_not_take_the_place_of_each_other(cx: &mut TestAppContext) {
        use saved_search_full::Operator::*;
        with_one_condition(cx, |this, id, input, cx| {
            pick_field(this, id, "dateAdded".to_owned(), cx);
            for (typed, steps, expected) in [
                ("2026-12-31", &[IsAfter, IsBefore][..], "2026-12-31"),
                ("2026-12-31", &[IsAfter, IsInTheLast], ""),
                ("2026-12-31", &[IsAfter, IsEmpty, IsInTheLast], ""),
                ("7 days", &[IsInTheLast, IsAfter], ""),
                ("7 days", &[IsInTheLast, IsEmpty, IsInTheLast], "7 days"),
            ] {
                pick_operator(this, id, steps[0], cx);
                input.update(cx, |input, cx| input.set_text(typed, cx));
                for operator in &steps[1..] {
                    pick_operator(this, id, *operator, cx);
                }
                assert_eq!(input.read(cx).text(), expected, "{typed} {steps:?}");
            }
            // In a text, "3 months" is only words.
            pick_field(this, id, "title".to_owned(), cx);
            input.update(cx, |input, cx| input.set_text("3 months", cx));
            pick_operator(this, id, Is, cx);
            assert_eq!(input.read(cx).text(), "3 months");
        });
    }

    #[gpui::test]
    fn another_field_keeps_the_operator_and_the_value_when_they_fit(cx: &mut TestAppContext) {
        with_one_condition(cx, |this, id, input, cx| {
            for (typed, operator, field, expected) in [
                ("quiet rooms", "doesNotContain", "creator", ("doesNotContain", "quiet rooms")),
                ("quiet rooms", "beginsWith", "note", ("contains", "quiet rooms")),
                ("quiet rooms", "contains", "itemType", ("is", "")),
                ("book", "contains", "dateAdded", ("is", "")),
                ("2026-12-31", "isAfter", "dateModified", ("isAfter", "2026-12-31")),
                ("2026-12-31", "isAfter", "date", ("isAfter", "2026-12-31")),
                ("2026-12-31", "isAfter", "title", ("is", "")),
            ] {
                let row = this.advanced_search.root_group.find_row_mut(id).expect("the condition");
                row.operator = operator.to_owned();
                input.update(cx, |input, cx| input.set_text(typed, cx));
                pick_field(this, id, field.to_owned(), cx);
                let (operator, value) = expected;
                assert_eq!(this.advanced_search.draft_tree(cx).children, [leaf(field, operator, value)]);
            }
        });
    }

    fn leaf(field: &str, operator: &str, value: &str) -> DraftNode {
        DraftNode::Leaf(DraftCondition {
            field: field.to_owned(),
            operator: operator.to_owned(),
            value: value.to_owned(),
        })
    }

    #[test]
    fn nested_group_add_remove_and_json_round_trip() {
        let mut root = DraftGroup::all(vec![leaf("title", "contains", "kidney")]);
        assert!(root.is_flat());

        let child = DraftGroup {
            match_all: false,
            children: vec![leaf("annotationType", "is", "highlight")],
        };
        assert!(root.add_group_at(&[], child, 0));
        assert!(!root.is_flat());
        assert!(root.add_leaf_at(
            &[1],
            DraftCondition {
                field: "annotationColor".to_owned(),
                operator: "is".to_owned(),
                value: "#ffd400".to_owned(),
            },
        ));
        assert_eq!(root.active_leaves().len(), 3);

        let json = root.to_json();
        assert_eq!(json["matchAll"], true);
        assert_eq!(json["children"][0]["kind"], "leaf");
        assert_eq!(json["children"][1]["kind"], "group");
        assert_eq!(json["children"][1]["matchAll"], false);
        assert_eq!(DraftGroup::from_json(&json), Some(root.clone()));

        // Removing the nested child group leaves the root flat again.
        assert!(root.remove_child_at(&[], 1));
        assert!(root.is_flat());
        assert_eq!(root.active_leaves().len(), 1);
    }

    #[test]
    fn valueless_operators_are_active_without_value_text() {
        assert!(is_valueless_operator("isEmpty"));
        assert!(is_valueless_operator("isNotEmpty"));
        assert!(!is_valueless_operator("contains"));
        assert!(!is_valueless_operator("isGreaterThan"));

        assert!(is_condition_active("isEmpty", ""));
        assert!(is_condition_active("isNotEmpty", "   "));
        assert!(!is_condition_active("contains", ""));

        let group = DraftGroup::all(vec![
            leaf("title", "contains", ""),
            leaf("note", "isEmpty", "ignored"),
            leaf("annotationColor", "isNotEmpty", ""),
        ]);
        let active = group.active_leaves();
        assert_eq!(active.len(), 2);
        assert_eq!(active[0].field, "note");
        assert_eq!(active[0].operator, "isEmpty");
        assert_eq!(active[0].value, "");
        assert_eq!(active[1].field, "annotationColor");
        assert_eq!(active[1].operator, "isNotEmpty");
        assert_eq!(active[1].value, "");

        let pruned = group.prune_active().unwrap();
        assert_eq!(pruned.children.len(), 2);
    }

    #[test]
    fn result_levels_and_option_flags_round_trip() {
        for lvl in ResultLevel::ALL {
            assert_eq!(ResultLevel::from_id(lvl.as_str()), Some(*lvl));
        }
        assert!(ResultLevel::from_id("unknown").is_none());

        let flags = options_to_flags(SavedSearchOptions {
            include_parents_and_children: true,
            search_subcollections: false,
            top_level_only: true,
            include_trash: true,
        });
        assert_eq!(
            flags,
            vec![
                AdvancedSearchOptionFlag::IncludeParentsAndChildren,
                AdvancedSearchOptionFlag::TopLevelOnly,
                AdvancedSearchOptionFlag::IncludeTrash,
            ]
        );
    }

    #[test]
    fn quick_search_prefill_parses_shorthands_nesting_and_negation() {
        let simple = parse_quick_query_to_group("by:smith tag:ml").unwrap();
        assert!(simple.match_all);
        assert_eq!(
            simple.children,
            vec![
                leaf("creator", "contains", "smith"),
                leaf("tag", "is", "ml"),
            ]
        );

        let nested =
            parse_quick_query_to_group("(title:kidney or title:liver) after:2020").unwrap();
        assert!(nested.match_all);
        assert_eq!(nested.children.len(), 2);
        match &nested.children[0] {
            DraftNode::Group(or_group) => {
                assert!(!or_group.match_all);
                assert_eq!(or_group.children.len(), 2);
            }
            other => panic!("expected nested OR group, got {other:?}"),
        }
        assert_eq!(nested.children[1], leaf("date", "isAfter", "2020"));

        let negated = parse_quick_query_to_group("-(tag:draft or note isEmpty)").unwrap();
        assert!(negated.match_all);
        assert_eq!(
            negated.children,
            vec![
                leaf("tag", "isNot", "draft"),
                leaf("note", "isNotEmpty", ""),
            ]
        );

        let valueless = parse_quick_query_to_group("annotationAuthor isNotEmpty").unwrap();
        assert_eq!(
            valueless.children,
            vec![leaf("annotationAuthor", "isNotEmpty", "")]
        );

        let plain = parse_quick_query_to_group("\"deep learning\"").unwrap();
        assert_eq!(
            plain.children,
            vec![leaf("anyField", "contains", "deep learning")]
        );

        assert!(parse_quick_query_to_group("   ").is_none());
    }

    #[test]
    fn new_c3_conditions_are_categorized_properly() {
        assert_eq!(field_group_category("title"), 0);
        assert_eq!(field_group_category("annotationType"), 1);
        assert_eq!(field_group_category("annotationColor"), 1);
        assert_eq!(field_group_category("annotationAuthor"), 1);
        assert_eq!(field_group_category("attachmentStorageType"), 2);
        assert_eq!(field_group_category("attachmentLastRead"), 2);
        assert_eq!(field_group_category("annotationCount"), 3);
        assert_eq!(field_group_category("attachmentCount"), 3);
        assert_eq!(field_group_category("noteCount"), 3);
        assert_eq!(field_group_category("tagCount"), 3);
    }

    #[test]
    fn depth_limit_is_enforced_in_draft_group() {
        let mut root = DraftGroup::default();
        assert!(!root.add_group_at(&[], DraftGroup::default(), MAX_GROUP_DEPTH));
        assert!(root.add_group_at(&[], DraftGroup::default(), MAX_GROUP_DEPTH - 1));
    }
}
