use std::path::PathBuf;

use zn_ui_state::ItemSection;

/// Maximum undo snapshots retained for layout edits.
pub const MAX_LAYOUT_HISTORY: usize = 30;

/// The dockable panes in the Library workspace: the three main panes, plus any item pane
/// section that was moved out of the item pane into a panel of its own.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PaneSlot {
    Sidebar,
    ItemList,
    Inspector,
    /// One section of the item pane (Abstract, Notes, ...) shown as its own panel.
    Section(ItemSection),
}

impl PaneSlot {
    pub const DEFAULT_ORDER: [PaneSlot; 3] = [
        PaneSlot::Sidebar,
        PaneSlot::ItemList,
        PaneSlot::Inspector,
    ];

    pub const fn id(self) -> &'static str {
        match self {
            Self::Sidebar => "sidebar",
            Self::ItemList => "itemList",
            Self::Inspector => "inspector",
            Self::Section(s) => s.pane_id(),
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim() {
            "sidebar" => Some(Self::Sidebar),
            "itemList" | "item_list" | "items" => Some(Self::ItemList),
            "inspector" | "itemPane" | "item" => Some(Self::Inspector),
            other => other
                .strip_prefix("section:")
                .and_then(ItemSection::parse)
                .map(Self::Section),
        }
    }

    pub const fn label(self) -> &'static str {
        match self {
            Self::Sidebar => "Sidebar",
            Self::ItemList => "Items",
            Self::Inspector => "Inspector",
            Self::Section(s) => s.label(),
        }
    }

    pub fn label_tr(self) -> gpui::SharedString {
        use zn_i18n::MsgId;
        match self {
            Self::Sidebar => zn_ui_theme::tr(MsgId::AppPaneSidebar),
            Self::ItemList => zn_ui_theme::tr(MsgId::ChromeDiagItems),
            Self::Inspector => zn_ui_theme::tr(MsgId::AppPaneInspector),
            Self::Section(s) => s.label_tr(),
        }
    }

    pub const fn icon(self) -> &'static str {
        match self {
            Self::Sidebar => "panel-left",
            Self::ItemList => "list",
            Self::Inspector => "panel-right",
            Self::Section(s) => s.icon(),
        }
    }

    pub const fn is_required(self) -> bool {
        matches!(self, Self::ItemList)
    }
}

/// Semantic column role for a 3-column dock frame.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[allow(dead_code)]
pub enum DockColumn {
    Left,
    Center,
    Right,
}

/// One or more panes stacked as tabs inside a single dock slot.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PaneStack {
    pub panes: Vec<PaneSlot>,
    pub active: PaneSlot,
}

impl PaneStack {
    pub fn single(slot: PaneSlot) -> Self {
        Self {
            panes: vec![slot],
            active: slot,
        }
    }

    pub fn visible_panes(&self, left_open: bool, right_open: bool) -> Vec<PaneSlot> {
        self.panes
            .iter()
            .copied()
            .filter(|&slot| DockLayoutState::is_slot_visible(slot, left_open, right_open))
            .collect()
    }

    pub fn active_visible(&self, left_open: bool, right_open: bool) -> Option<PaneSlot> {
        if DockLayoutState::is_slot_visible(self.active, left_open, right_open) {
            return Some(self.active);
        }
        self.panes
            .iter()
            .copied()
            .find(|&slot| DockLayoutState::is_slot_visible(slot, left_open, right_open))
    }
}

/// Spatial drop targets supported by the drag-to-dock layout editor.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DockDropTarget {
    /// Insert dragged pane into its own column immediately before `col`.
    BeforeColumn(usize),
    /// Insert dragged pane into its own column immediately after `col`.
    AfterColumn(usize),
    /// Split vertically above `(col, stack)`.
    SplitAbove { col: usize, stack: usize },
    /// Split vertically below `(col, stack)`.
    SplitBelow { col: usize, stack: usize },
    /// Stack dragged pane as a tab inside `(col, stack)`.
    StackTab { col: usize, stack: usize },
}

/// Drag payload attached to pane headers and stacked tabs in Edit Layout mode.
#[derive(Debug, Clone)]
pub struct DragPanePayload {
    pub slot: PaneSlot,
    pub label: String,
}

/// Immutable snapshot of column/stack layout used by the Undo stack.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DockLayoutSnapshot {
    pub columns: Vec<Vec<PaneStack>>,
}

/// Curated workspace layout presets for the Quiet Paper shell.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PaneLayoutPreset {
    Standard,
    InspectorLeft,
    LeftStack,
    FocusList,
    WideInspector,
}

impl PaneLayoutPreset {
    pub const ALL: &'static [PaneLayoutPreset] = &[
        PaneLayoutPreset::Standard,
        PaneLayoutPreset::InspectorLeft,
        PaneLayoutPreset::LeftStack,
        PaneLayoutPreset::FocusList,
        PaneLayoutPreset::WideInspector,
    ];

    pub const fn label(self) -> &'static str {
        match self {
            Self::Standard => "Standard",
            Self::InspectorLeft => "Inspector Left",
            Self::LeftStack => "Sidebar + Inspector Left",
            Self::FocusList => "Focus",
            Self::WideInspector => "Wide Inspector",
        }
    }

    pub fn label_tr(self) -> gpui::SharedString {
        use zn_i18n::MsgId;
        zn_ui_theme::tr(match self {
            Self::Standard => MsgId::SettingsChoiceStandard,
            Self::InspectorLeft => MsgId::AppLayoutInspectorLeft,
            Self::LeftStack => MsgId::AppLayoutLeftStack,
            Self::FocusList => MsgId::AppLayoutFocus,
            Self::WideInspector => MsgId::AppLayoutWideInspector,
        })
    }

    pub const fn id(self) -> &'static str {
        match self {
            Self::Standard => "standard",
            Self::InspectorLeft => "inspector-left",
            Self::LeftStack => "left-stack",
            Self::FocusList => "focus-list",
            Self::WideInspector => "wide-inspector",
        }
    }
}

/// Pane visibility and width adjustments produced when applying a layout preset or reset.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PresetPaneEffect {
    pub left_open: Option<bool>,
    pub right_open: Option<bool>,
    pub sidebar_width: Option<f32>,
    pub itempane_width: Option<f32>,
}

/// Persistent state for multi-column, vertical split, and tabbed pane docking with Undo history.
#[derive(Debug, Clone)]
pub struct DockLayoutState {
    /// Non-empty columns left-to-right; each column holds 1+ vertical `PaneStack`s.
    /// Invariant: every `PaneSlot` in `PaneSlot::DEFAULT_ORDER` appears in exactly one stack.
    pub columns: Vec<Vec<PaneStack>>,
    pub edit_mode: bool,
    history: Vec<DockLayoutSnapshot>,
    path: Option<PathBuf>,
}

impl Default for DockLayoutState {
    fn default() -> Self {
        Self::new_in_memory()
    }
}

/// Resolve `<config_dir>/pane-layout.json` cross-platform (in-memory `None` in demo mode or on `wasm32`).
pub fn pane_layout_path(is_demo: bool) -> Option<PathBuf> {
    #[cfg(target_arch = "wasm32")]
    {
        let _ = is_demo;
        None
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        if is_demo {
            return None;
        }
        Some(zn_ui_theme::platform::app_config_dir().join("pane-layout.json"))
    }
}

fn columns_from_order(order: [PaneSlot; 3]) -> Vec<Vec<PaneStack>> {
    order
        .into_iter()
        .map(|slot| vec![PaneStack::single(slot)])
        .collect()
}

fn validate_columns(columns: &[Vec<PaneStack>]) -> bool {
    if columns.is_empty() {
        return false;
    }
    let mut seen: Vec<PaneSlot> = Vec::with_capacity(3);
    for col in columns {
        if col.is_empty() {
            return false;
        }
        for st in col {
            if st.panes.is_empty() || !st.panes.contains(&st.active) {
                return false;
            }
            for &slot in &st.panes {
                if seen.contains(&slot) {
                    return false;
                }
                seen.push(slot);
            }
        }
    }
    // The three main panes are always there; item pane sections may or may not be.
    PaneSlot::DEFAULT_ORDER.iter().all(|s| seen.contains(s))
}

impl DockLayoutState {
    pub fn new(is_demo: bool) -> Self {
        Self::load(pane_layout_path(is_demo))
    }

    pub fn new_in_memory() -> Self {
        Self {
            columns: columns_from_order(PaneSlot::DEFAULT_ORDER),
            edit_mode: false,
            history: Vec::new(),
            path: None,
        }
    }

    pub fn load(path: Option<PathBuf>) -> Self {
        #[allow(unused_mut)]
        let mut st = Self::new_in_memory();
        #[cfg(not(target_arch = "wasm32"))]
        if let Some(ref p) = path {
            if let Ok(raw) = std::fs::read_to_string(p) {
                if let Some(columns) = Self::from_json(&raw) {
                    st.columns = columns;
                }
            }
        }
        st.path = path;
        st
    }

    pub fn save(&self) -> std::io::Result<()> {
        #[cfg(target_arch = "wasm32")]
        {
            Ok(())
        }
        #[cfg(not(target_arch = "wasm32"))]
        {
            let Some(ref path) = self.path else {
                return Ok(());
            };
            if let Some(parent) = path.parent() {
                std::fs::create_dir_all(parent)?;
            }
            std::fs::write(path, self.to_json())
        }
    }

    pub fn is_slot_visible(slot: PaneSlot, left_open: bool, right_open: bool) -> bool {
        match slot {
            PaneSlot::Sidebar => left_open,
            PaneSlot::ItemList => true,
            PaneSlot::Inspector => right_open,
            // A section panel stays visible even when the item pane itself is hidden.
            PaneSlot::Section(_) => true,
        }
    }

    /// The item pane sections currently shown as panels of their own.
    pub fn section_slots(&self) -> Vec<ItemSection> {
        let mut out = Vec::new();
        for col in &self.columns {
            for stack in col {
                for slot in &stack.panes {
                    if let PaneSlot::Section(s) = slot {
                        out.push(*s);
                    }
                }
            }
        }
        out
    }

    /// Put a section panel back into the item pane (it disappears from the layout).
    pub fn return_section(&mut self, section: ItemSection) -> bool {
        let slot = PaneSlot::Section(section);
        let Some((c, s, p)) = self.locate(slot) else {
            return false;
        };
        let mut cols = self.columns.clone();
        {
            let st = &mut cols[c][s];
            st.panes.remove(p);
            if !st.panes.is_empty() && st.active == slot {
                st.active = st.panes[p.min(st.panes.len() - 1)];
            }
        }
        if cols[c][s].panes.is_empty() {
            cols[c].remove(s);
        }
        if cols[c].is_empty() {
            cols.remove(c);
        }
        if !validate_columns(&cols) {
            return false;
        }
        self.push_history();
        self.columns = cols;
        let _ = self.save();
        true
    }

    /// Show a section as a panel directly below the item list.
    pub fn dock_section_below_item_list(&mut self, section: ItemSection) -> bool {
        let Some((col, stack, _)) = self.locate(PaneSlot::ItemList) else {
            return false;
        };
        self.apply_drop(PaneSlot::Section(section), DockDropTarget::SplitBelow { col, stack })
    }

    /// Show a section as a panel in a new column at the right edge of the window.
    pub fn dock_section_in_own_column(&mut self, section: ItemSection) -> bool {
        let last = self.columns.len().saturating_sub(1);
        self.apply_drop(PaneSlot::Section(section), DockDropTarget::AfterColumn(last))
    }

    pub fn locate(&self, slot: PaneSlot) -> Option<(usize, usize, usize)> {
        for (c_idx, col) in self.columns.iter().enumerate() {
            for (s_idx, stack) in col.iter().enumerate() {
                if let Some(p_idx) = stack.panes.iter().position(|&s| s == slot) {
                    return Some((c_idx, s_idx, p_idx));
                }
            }
        }
        None
    }

    /// Flattened pane order (left-to-right columns, top-to-bottom stacks, tab order).
    #[allow(dead_code)]
    pub fn flat_order(&self) -> Vec<PaneSlot> {
        let mut out = Vec::with_capacity(3);
        for col in &self.columns {
            for stack in col {
                out.extend_from_slice(&stack.panes);
            }
        }
        out
    }

    /// Returns the 3-slot column order when the layout is a flat 3-column layout without splits or tab stacks.
    pub fn simple_three_column_order(&self) -> Option<[PaneSlot; 3]> {
        if self.columns.len() != 3 {
            return None;
        }
        let mut out = [PaneSlot::Sidebar; 3];
        for (i, col) in self.columns.iter().enumerate() {
            if col.len() != 1 || col[0].panes.len() != 1 {
                return None;
            }
            if matches!(col[0].panes[0], PaneSlot::Section(_)) {
                return None;
            }
            out[i] = col[0].panes[0];
        }
        Some(out)
    }

    fn push_history(&mut self) {
        self.history.push(DockLayoutSnapshot {
            columns: self.columns.clone(),
        });
        if self.history.len() > MAX_LAYOUT_HISTORY {
            let excess = self.history.len() - MAX_LAYOUT_HISTORY;
            self.history.drain(0..excess);
        }
    }

    pub fn can_undo(&self) -> bool {
        !self.history.is_empty()
    }

    #[cfg(test)]
    pub fn history_len(&self) -> usize {
        self.history.len()
    }

    pub fn undo(&mut self) -> bool {
        let Some(prev) = self.history.pop() else {
            return false;
        };
        if validate_columns(&prev.columns) {
            self.columns = prev.columns;
            let _ = self.save();
            true
        } else {
            false
        }
    }

    /// Columns after adding `dragged` (which is not in the layout yet) at `target`.
    fn compute_insert(&self, dragged: PaneSlot, target: DockDropTarget) -> Option<Vec<Vec<PaneStack>>> {
        let mut cols = self.columns.clone();
        match target {
            DockDropTarget::BeforeColumn(c) => {
                if c > cols.len() {
                    return None;
                }
                cols.insert(c, vec![PaneStack::single(dragged)]);
            }
            DockDropTarget::AfterColumn(c) => {
                if c >= cols.len() {
                    return None;
                }
                cols.insert(c + 1, vec![PaneStack::single(dragged)]);
            }
            DockDropTarget::SplitAbove { col, stack } => {
                let col_vec = cols.get_mut(col)?;
                if stack >= col_vec.len() {
                    return None;
                }
                col_vec.insert(stack, PaneStack::single(dragged));
            }
            DockDropTarget::SplitBelow { col, stack } => {
                let col_vec = cols.get_mut(col)?;
                if stack >= col_vec.len() {
                    return None;
                }
                col_vec.insert(stack + 1, PaneStack::single(dragged));
            }
            DockDropTarget::StackTab { col, stack } => {
                let target_stack = cols.get_mut(col)?.get_mut(stack)?;
                target_stack.panes.push(dragged);
                target_stack.active = dragged;
            }
        }
        validate_columns(&cols).then_some(cols)
    }

    /// Compute the resulting columns if `dragged` were dropped onto `target`.
    /// Returns `None` if the drop is invalid or would produce no layout change.
    fn compute_drop(&self, dragged: PaneSlot, target: DockDropTarget) -> Option<Vec<Vec<PaneStack>>> {
        let Some((from_col, from_stack, from_pane)) = self.locate(dragged) else {
            // A section still in the item pane: it is not in the layout yet, so it is added.
            return match dragged {
                PaneSlot::Section(_) => self.compute_insert(dragged, target),
                _ => None,
            };
        };

        // Validate target indices against the current layout.
        match target {
            DockDropTarget::BeforeColumn(c) => {
                if c > self.columns.len() {
                    return None;
                }
            }
            DockDropTarget::AfterColumn(c) => {
                if c >= self.columns.len() {
                    return None;
                }
            }
            DockDropTarget::SplitAbove { col, stack }
            | DockDropTarget::SplitBelow { col, stack } => {
                if col >= self.columns.len() || stack >= self.columns[col].len() {
                    return None;
                }
                if col == from_col && stack == from_stack && self.columns[col][stack].panes.len() == 1
                {
                    return None;
                }
            }
            DockDropTarget::StackTab { col, stack } => {
                if col >= self.columns.len() || stack >= self.columns[col].len() {
                    return None;
                }
                if col == from_col && stack == from_stack {
                    return None;
                }
            }
        }

        let mut cols = self.columns.clone();
        let stack_will_empty = cols[from_col][from_stack].panes.len() == 1;
        let col_will_empty = stack_will_empty && cols[from_col].len() == 1;

        // Remove `dragged` from its source stack.
        {
            let src_stack = &mut cols[from_col][from_stack];
            src_stack.panes.remove(from_pane);
            if !src_stack.panes.is_empty() && src_stack.active == dragged {
                let next_idx = from_pane.min(src_stack.panes.len() - 1);
                src_stack.active = src_stack.panes[next_idx];
            }
        }
        if stack_will_empty {
            cols[from_col].remove(from_stack);
        }
        if col_will_empty {
            cols.remove(from_col);
        }

        // Insert `dragged` into the adjusted target location.
        match target {
            DockDropTarget::BeforeColumn(mut c) => {
                if col_will_empty && from_col < c {
                    c -= 1;
                }
                let insert_at = c.min(cols.len());
                cols.insert(insert_at, vec![PaneStack::single(dragged)]);
            }
            DockDropTarget::AfterColumn(c) => {
                let mut insert_at = c + 1;
                if col_will_empty && from_col < insert_at {
                    insert_at -= 1;
                }
                let insert_at = insert_at.min(cols.len());
                cols.insert(insert_at, vec![PaneStack::single(dragged)]);
            }
            DockDropTarget::SplitAbove { mut col, mut stack } => {
                if col_will_empty {
                    if from_col == col {
                        return None;
                    }
                    if from_col < col {
                        col -= 1;
                    }
                } else if stack_will_empty && from_col == col && from_stack < stack {
                    stack -= 1;
                }
                let col_vec = cols.get_mut(col)?;
                let insert_at = stack.min(col_vec.len());
                col_vec.insert(insert_at, PaneStack::single(dragged));
            }
            DockDropTarget::SplitBelow { mut col, stack } => {
                let mut insert_at = stack + 1;
                if col_will_empty {
                    if from_col == col {
                        return None;
                    }
                    if from_col < col {
                        col -= 1;
                    }
                } else if stack_will_empty && from_col == col && from_stack < insert_at {
                    insert_at -= 1;
                }
                let col_vec = cols.get_mut(col)?;
                let insert_at = insert_at.min(col_vec.len());
                col_vec.insert(insert_at, PaneStack::single(dragged));
            }
            DockDropTarget::StackTab { mut col, mut stack } => {
                if col_will_empty {
                    if from_col == col {
                        return None;
                    }
                    if from_col < col {
                        col -= 1;
                    }
                } else if stack_will_empty && from_col == col {
                    if from_stack == stack {
                        return None;
                    }
                    if from_stack < stack {
                        stack -= 1;
                    }
                }
                let target_stack = cols.get_mut(col)?.get_mut(stack)?;
                if !target_stack.panes.contains(&dragged) {
                    target_stack.panes.push(dragged);
                }
                target_stack.active = dragged;
            }
        }

        if !validate_columns(&cols) || cols == self.columns {
            return None;
        }
        Some(cols)
    }

    /// Returns `true` if dropping `dragged` onto `target` would produce a valid layout change.
    pub fn can_apply_drop(&self, dragged: PaneSlot, target: DockDropTarget) -> bool {
        self.compute_drop(dragged, target).is_some()
    }

    /// Apply a drag-to-dock move, recording an undo snapshot if the layout changed.
    pub fn apply_drop(&mut self, dragged: PaneSlot, target: DockDropTarget) -> bool {
        let Some(next) = self.compute_drop(dragged, target) else {
            return false;
        };
        self.push_history();
        self.columns = next;
        let _ = self.save();
        true
    }

    /// Switch the active tab inside `(col, stack)` to `slot`.
    pub fn activate_stack_tab(&mut self, col: usize, stack: usize, slot: PaneSlot) -> bool {
        let Some(st) = self.columns.get_mut(col).and_then(|c| c.get_mut(stack)) else {
            return false;
        };
        if !st.panes.contains(&slot) || st.active == slot {
            return false;
        }
        st.active = slot;
        let _ = self.save();
        true
    }

    #[allow(dead_code)]
    pub fn swap_slots(&mut self, a: PaneSlot, b: PaneSlot) -> bool {
        if a == b {
            return false;
        }
        let Some((ca, sa, pa)) = self.locate(a) else {
            return false;
        };
        let Some((cb, sb, pb)) = self.locate(b) else {
            return false;
        };
        self.push_history();
        self.columns[ca][sa].panes[pa] = b;
        self.columns[cb][sb].panes[pb] = a;
        if (ca, sa) != (cb, sb) {
            if self.columns[ca][sa].active == a {
                self.columns[ca][sa].active = b;
            }
            if self.columns[cb][sb].active == b {
                self.columns[cb][sb].active = a;
            }
        }
        let _ = self.save();
        true
    }

    pub fn move_left(&mut self, slot: PaneSlot) -> bool {
        let Some((col, _stack, _pane)) = self.locate(slot) else {
            return false;
        };
        let alone_in_col = self.columns[col].len() == 1 && self.columns[col][0].panes.len() == 1;
        if alone_in_col {
            if col == 0 {
                return false;
            }
            self.push_history();
            self.columns.swap(col - 1, col);
            let _ = self.save();
            true
        } else {
            self.apply_drop(slot, DockDropTarget::BeforeColumn(col))
        }
    }

    pub fn move_right(&mut self, slot: PaneSlot) -> bool {
        let Some((col, _stack, _pane)) = self.locate(slot) else {
            return false;
        };
        let alone_in_col = self.columns[col].len() == 1 && self.columns[col][0].panes.len() == 1;
        if alone_in_col {
            if col + 1 >= self.columns.len() {
                return false;
            }
            self.push_history();
            self.columns.swap(col, col + 1);
            let _ = self.save();
            true
        } else {
            self.apply_drop(slot, DockDropTarget::AfterColumn(col))
        }
    }

    pub fn apply_preset(&mut self, preset: PaneLayoutPreset) -> PresetPaneEffect {
        let (next_columns, effect) = match preset {
            PaneLayoutPreset::Standard => (
                columns_from_order([PaneSlot::Sidebar, PaneSlot::ItemList, PaneSlot::Inspector]),
                PresetPaneEffect {
                    left_open: Some(true),
                    right_open: Some(true),
                    sidebar_width: Some(244.0),
                    itempane_width: Some(390.0),
                },
            ),
            PaneLayoutPreset::InspectorLeft => (
                columns_from_order([PaneSlot::Inspector, PaneSlot::ItemList, PaneSlot::Sidebar]),
                PresetPaneEffect {
                    left_open: Some(true),
                    right_open: Some(true),
                    sidebar_width: None,
                    itempane_width: None,
                },
            ),
            PaneLayoutPreset::LeftStack => (
                columns_from_order([PaneSlot::Sidebar, PaneSlot::Inspector, PaneSlot::ItemList]),
                PresetPaneEffect {
                    left_open: Some(true),
                    right_open: Some(true),
                    sidebar_width: None,
                    itempane_width: None,
                },
            ),
            PaneLayoutPreset::FocusList => (
                columns_from_order([PaneSlot::Sidebar, PaneSlot::ItemList, PaneSlot::Inspector]),
                PresetPaneEffect {
                    left_open: Some(true),
                    right_open: Some(false),
                    sidebar_width: None,
                    itempane_width: None,
                },
            ),
            PaneLayoutPreset::WideInspector => (
                columns_from_order([PaneSlot::Sidebar, PaneSlot::ItemList, PaneSlot::Inspector]),
                PresetPaneEffect {
                    left_open: Some(true),
                    right_open: Some(true),
                    sidebar_width: Some(220.0),
                    itempane_width: Some(500.0),
                },
            ),
        };
        if next_columns != self.columns {
            self.push_history();
            self.columns = next_columns;
        }
        let _ = self.save();
        effect
    }

    pub fn reset(&mut self) -> PresetPaneEffect {
        let standard = columns_from_order(PaneSlot::DEFAULT_ORDER);
        if self.columns != standard {
            self.push_history();
            self.columns = standard;
        }
        let _ = self.save();
        PresetPaneEffect {
            left_open: Some(true),
            right_open: Some(true),
            sidebar_width: Some(244.0),
            itempane_width: Some(390.0),
        }
    }

    pub fn active_preset(
        &self,
        left_open: bool,
        right_open: bool,
        itempane_width: f32,
    ) -> Option<PaneLayoutPreset> {
        let order = self.simple_three_column_order()?;
        match order {
            [PaneSlot::Inspector, PaneSlot::ItemList, PaneSlot::Sidebar]
                if left_open && right_open =>
            {
                Some(PaneLayoutPreset::InspectorLeft)
            }
            [PaneSlot::Sidebar, PaneSlot::Inspector, PaneSlot::ItemList]
                if left_open && right_open =>
            {
                Some(PaneLayoutPreset::LeftStack)
            }
            [PaneSlot::Sidebar, PaneSlot::ItemList, PaneSlot::Inspector] => {
                if !right_open {
                    Some(PaneLayoutPreset::FocusList)
                } else if left_open && itempane_width >= 470.0 {
                    Some(PaneLayoutPreset::WideInspector)
                } else if left_open {
                    Some(PaneLayoutPreset::Standard)
                } else {
                    None
                }
            }
            _ => None,
        }
    }

    pub fn to_json(&self) -> String {
        let mut out = String::from("{\n  \"version\": 2,\n  \"columns\": [\n");
        for (c_idx, col) in self.columns.iter().enumerate() {
            out.push_str("    [\n");
            for (s_idx, stack) in col.iter().enumerate() {
                out.push_str("      { \"panes\": [");
                for (p_idx, slot) in stack.panes.iter().enumerate() {
                    if p_idx > 0 {
                        out.push_str(", ");
                    }
                    out.push('"');
                    out.push_str(slot.id());
                    out.push('"');
                }
                out.push_str("], \"active\": \"");
                out.push_str(stack.active.id());
                out.push_str("\" }");
                if s_idx + 1 < col.len() {
                    out.push(',');
                }
                out.push('\n');
            }
            out.push_str("    ]");
            if c_idx + 1 < self.columns.len() {
                out.push(',');
            }
            out.push('\n');
        }
        out.push_str("  ]\n}\n");
        out
    }

    /// Parse v2 `columns` JSON or gracefully migrate legacy v1 `order` JSON.
    pub fn from_json(raw: &str) -> Option<Vec<Vec<PaneStack>>> {
        if let Some(cols) = parse_v2_columns_json(raw) {
            if validate_columns(&cols) {
                return Some(cols);
            }
            return None;
        }
        let legacy = parse_legacy_v1_order_json(raw)?;
        Some(columns_from_order(legacy))
    }
}

/// Minimal zero-dependency JSON cursor for `pane-layout.json` parsing.
struct JsonCursor<'a> {
    bytes: &'a [u8],
    pos: usize,
}

impl<'a> JsonCursor<'a> {
    fn new(src: &'a str) -> Self {
        Self {
            bytes: src.as_bytes(),
            pos: 0,
        }
    }

    fn skip_ws(&mut self) {
        while self.pos < self.bytes.len() && self.bytes[self.pos].is_ascii_whitespace() {
            self.pos += 1;
        }
    }

    fn peek(&mut self) -> Option<u8> {
        self.skip_ws();
        self.bytes.get(self.pos).copied()
    }

    fn consume(&mut self, expected: u8) -> bool {
        self.skip_ws();
        if self.bytes.get(self.pos) == Some(&expected) {
            self.pos += 1;
            true
        } else {
            false
        }
    }

    fn parse_string(&mut self) -> Option<String> {
        if !self.consume(b'"') {
            return None;
        }
        let mut out = String::new();
        while self.pos < self.bytes.len() {
            let b = self.bytes[self.pos];
            self.pos += 1;
            if b == b'"' {
                return Some(out);
            }
            if b == b'\\' {
                let esc = *self.bytes.get(self.pos)?;
                self.pos += 1;
                match esc {
                    b'"' => out.push('"'),
                    b'\\' => out.push('\\'),
                    b'/' => out.push('/'),
                    b'n' => out.push('\n'),
                    b'r' => out.push('\r'),
                    b't' => out.push('\t'),
                    _ => out.push(esc as char),
                }
            } else {
                out.push(b as char);
            }
        }
        None
    }

    fn skip_value(&mut self) -> Option<()> {
        match self.peek()? {
            b'"' => {
                let _ = self.parse_string()?;
                Some(())
            }
            b'{' => {
                self.pos += 1;
                if self.consume(b'}') {
                    return Some(());
                }
                loop {
                    let _ = self.parse_string()?;
                    if !self.consume(b':') {
                        return None;
                    }
                    self.skip_value()?;
                    if self.consume(b',') {
                        continue;
                    }
                    return self.consume(b'}').then_some(());
                }
            }
            b'[' => {
                self.pos += 1;
                if self.consume(b']') {
                    return Some(());
                }
                loop {
                    self.skip_value()?;
                    if self.consume(b',') {
                        continue;
                    }
                    return self.consume(b']').then_some(());
                }
            }
            _ => {
                // Number, bool, or null token
                let start = self.pos;
                while self.pos < self.bytes.len() {
                    let b = self.bytes[self.pos];
                    if b.is_ascii_whitespace() || matches!(b, b',' | b'}' | b']') {
                        break;
                    }
                    self.pos += 1;
                }
                (self.pos > start).then_some(())
            }
        }
    }

    fn parse_slot_array(&mut self) -> Option<Vec<PaneSlot>> {
        if !self.consume(b'[') {
            return None;
        }
        let mut slots = Vec::new();
        if self.consume(b']') {
            return Some(slots);
        }
        loop {
            let raw = self.parse_string()?;
            let slot = PaneSlot::parse(&raw)?;
            slots.push(slot);
            if self.consume(b',') {
                continue;
            }
            if self.consume(b']') {
                return Some(slots);
            }
            return None;
        }
    }

    fn parse_stack_object(&mut self) -> Option<PaneStack> {
        if !self.consume(b'{') {
            return None;
        }
        let mut panes: Option<Vec<PaneSlot>> = None;
        let mut active: Option<PaneSlot> = None;
        if self.consume(b'}') {
            return None;
        }
        loop {
            let key = self.parse_string()?;
            if !self.consume(b':') {
                return None;
            }
            match key.as_str() {
                "panes" => {
                    panes = Some(self.parse_slot_array()?);
                }
                "active" => {
                    let raw = self.parse_string()?;
                    active = PaneSlot::parse(&raw);
                }
                _ => {
                    self.skip_value()?;
                }
            }
            if self.consume(b',') {
                continue;
            }
            if self.consume(b'}') {
                break;
            }
            return None;
        }
        let panes = panes?;
        if panes.is_empty() {
            return None;
        }
        let active = active
            .filter(|a| panes.contains(a))
            .unwrap_or(panes[0]);
        Some(PaneStack { panes, active })
    }

    fn parse_columns_array(&mut self) -> Option<Vec<Vec<PaneStack>>> {
        if !self.consume(b'[') {
            return None;
        }
        let mut columns = Vec::new();
        if self.consume(b']') {
            return Some(columns);
        }
        loop {
            if !self.consume(b'[') {
                return None;
            }
            let mut stacks = Vec::new();
            if !self.consume(b']') {
                loop {
                    stacks.push(self.parse_stack_object()?);
                    if self.consume(b',') {
                        continue;
                    }
                    if self.consume(b']') {
                        break;
                    }
                    return None;
                }
            }
            columns.push(stacks);
            if self.consume(b',') {
                continue;
            }
            if self.consume(b']') {
                return Some(columns);
            }
            return None;
        }
    }
}

fn parse_v2_columns_json(raw: &str) -> Option<Vec<Vec<PaneStack>>> {
    let mut cur = JsonCursor::new(raw);
    if !cur.consume(b'{') {
        return None;
    }
    if cur.consume(b'}') {
        return None;
    }
    let mut found_columns: Option<Vec<Vec<PaneStack>>> = None;
    loop {
        let key = cur.parse_string()?;
        if !cur.consume(b':') {
            return None;
        }
        if key == "columns" {
            found_columns = Some(cur.parse_columns_array()?);
        } else {
            cur.skip_value()?;
        }
        if cur.consume(b',') {
            continue;
        }
        if cur.consume(b'}') {
            break;
        }
        return None;
    }
    found_columns
}

fn parse_legacy_v1_order_json(raw: &str) -> Option<[PaneSlot; 3]> {
    let order_key_pos = raw.find("\"order\"")?;
    let after_key = &raw[order_key_pos + "\"order\"".len()..];
    let bracket_start = after_key.find('[')?;
    let after_bracket = &after_key[bracket_start + 1..];
    let bracket_end = after_bracket.find(']')?;
    let inner = &after_bracket[..bracket_end];

    let mut parsed: Vec<PaneSlot> = Vec::with_capacity(3);
    let mut rest = inner;
    while let Some(q1) = rest.find('"') {
        let after_q1 = &rest[q1 + 1..];
        let q2 = after_q1.find('"')?;
        let token = &after_q1[..q2];
        let slot = PaneSlot::parse(token)?;
        if parsed.contains(&slot) {
            return None;
        }
        parsed.push(slot);
        rest = &after_q1[q2 + 1..];
    }

    if parsed.len() == 3 {
        Some([parsed[0], parsed[1], parsed[2]])
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn presets_apply_expected_order_and_effects() {
        let mut dock = DockLayoutState::new_in_memory();
        assert_eq!(
            dock.simple_three_column_order(),
            Some([PaneSlot::Sidebar, PaneSlot::ItemList, PaneSlot::Inspector])
        );

        let eff = dock.apply_preset(PaneLayoutPreset::InspectorLeft);
        assert_eq!(
            dock.simple_three_column_order(),
            Some([PaneSlot::Inspector, PaneSlot::ItemList, PaneSlot::Sidebar])
        );
        assert_eq!(eff.left_open, Some(true));
        assert_eq!(eff.right_open, Some(true));
        assert_eq!(
            dock.active_preset(true, true, 390.0),
            Some(PaneLayoutPreset::InspectorLeft)
        );

        let _ = dock.apply_preset(PaneLayoutPreset::LeftStack);
        assert_eq!(
            dock.simple_three_column_order(),
            Some([PaneSlot::Sidebar, PaneSlot::Inspector, PaneSlot::ItemList])
        );
        assert_eq!(
            dock.active_preset(true, true, 390.0),
            Some(PaneLayoutPreset::LeftStack)
        );

        let focus = dock.apply_preset(PaneLayoutPreset::FocusList);
        assert_eq!(focus.right_open, Some(false));
        assert_eq!(
            dock.active_preset(true, false, 390.0),
            Some(PaneLayoutPreset::FocusList)
        );

        let wide = dock.apply_preset(PaneLayoutPreset::WideInspector);
        assert_eq!(wide.itempane_width, Some(500.0));
        assert_eq!(
            dock.active_preset(true, true, 500.0),
            Some(PaneLayoutPreset::WideInspector)
        );

        let reset = dock.reset();
        assert_eq!(
            dock.simple_three_column_order(),
            Some([PaneSlot::Sidebar, PaneSlot::ItemList, PaneSlot::Inspector])
        );
        assert_eq!(reset.left_open, Some(true));
        assert_eq!(reset.right_open, Some(true));
        assert_eq!(reset.itempane_width, Some(390.0));
    }

    #[test]
    fn swap_slots_and_move_left_right() {
        let mut dock = DockLayoutState::new_in_memory();

        assert!(!dock.move_left(PaneSlot::Sidebar));
        assert!(!dock.move_right(PaneSlot::Inspector));
        assert!(!dock.swap_slots(PaneSlot::ItemList, PaneSlot::ItemList));

        assert!(dock.move_right(PaneSlot::Sidebar));
        assert_eq!(
            dock.simple_three_column_order(),
            Some([PaneSlot::ItemList, PaneSlot::Sidebar, PaneSlot::Inspector])
        );

        assert!(dock.move_left(PaneSlot::Inspector));
        assert_eq!(
            dock.simple_three_column_order(),
            Some([PaneSlot::ItemList, PaneSlot::Inspector, PaneSlot::Sidebar])
        );

        assert!(dock.swap_slots(PaneSlot::ItemList, PaneSlot::Sidebar));
        assert_eq!(
            dock.simple_three_column_order(),
            Some([PaneSlot::Sidebar, PaneSlot::Inspector, PaneSlot::ItemList])
        );
    }

    #[test]
    fn vertical_splits_above_and_below() {
        let mut dock = DockLayoutState::new_in_memory();

        // Split Inspector below ItemList (column 1)
        assert!(dock.apply_drop(
            PaneSlot::Inspector,
            DockDropTarget::SplitBelow { col: 1, stack: 0 }
        ));
        assert_eq!(dock.columns.len(), 2);
        assert_eq!(dock.columns[0], vec![PaneStack::single(PaneSlot::Sidebar)]);
        assert_eq!(
            dock.columns[1],
            vec![
                PaneStack::single(PaneSlot::ItemList),
                PaneStack::single(PaneSlot::Inspector),
            ]
        );
        assert_eq!(dock.active_preset(true, true, 390.0), None);

        // Reorder within the same column: place Inspector above ItemList
        assert!(dock.apply_drop(
            PaneSlot::Inspector,
            DockDropTarget::SplitAbove { col: 1, stack: 0 }
        ));
        assert_eq!(
            dock.columns[1],
            vec![
                PaneStack::single(PaneSlot::Inspector),
                PaneStack::single(PaneSlot::ItemList),
            ]
        );

        // No-op split above/below self when alone in stack returns false
        assert!(!dock.apply_drop(
            PaneSlot::Inspector,
            DockDropTarget::SplitAbove { col: 1, stack: 0 }
        ));
        assert!(!dock.apply_drop(
            PaneSlot::Inspector,
            DockDropTarget::SplitBelow { col: 1, stack: 0 }
        ));

        // Split Sidebar above Inspector -> all 3 stacked vertically in 1 column
        assert!(dock.apply_drop(
            PaneSlot::Sidebar,
            DockDropTarget::SplitAbove { col: 1, stack: 0 }
        ));
        assert_eq!(dock.columns.len(), 1);
        assert_eq!(
            dock.columns[0],
            vec![
                PaneStack::single(PaneSlot::Sidebar),
                PaneStack::single(PaneSlot::Inspector),
                PaneStack::single(PaneSlot::ItemList),
            ]
        );
    }

    #[test]
    fn tab_stacking_and_activation_and_detaching() {
        let mut dock = DockLayoutState::new_in_memory();

        // Stack Inspector onto Sidebar as a tab
        assert!(dock.apply_drop(
            PaneSlot::Inspector,
            DockDropTarget::StackTab { col: 0, stack: 0 }
        ));
        assert_eq!(dock.columns.len(), 2);
        assert_eq!(
            dock.columns[0][0],
            PaneStack {
                panes: vec![PaneSlot::Sidebar, PaneSlot::Inspector],
                active: PaneSlot::Inspector,
            }
        );

        // Dropping onto its own stack as a tab is a no-op
        assert!(!dock.apply_drop(
            PaneSlot::Inspector,
            DockDropTarget::StackTab { col: 0, stack: 0 }
        ));

        // Activate Sidebar tab
        assert!(dock.activate_stack_tab(0, 0, PaneSlot::Sidebar));
        assert_eq!(dock.columns[0][0].active, PaneSlot::Sidebar);
        assert!(!dock.activate_stack_tab(0, 0, PaneSlot::Sidebar));
        assert!(!dock.activate_stack_tab(0, 0, PaneSlot::ItemList));

        // Detach Inspector from the shared tab stack into a vertical split below Sidebar
        assert!(dock.apply_drop(
            PaneSlot::Inspector,
            DockDropTarget::SplitBelow { col: 0, stack: 0 }
        ));
        assert_eq!(dock.columns[0].len(), 2);
        assert_eq!(dock.columns[0][0], PaneStack::single(PaneSlot::Sidebar));
        assert_eq!(dock.columns[0][1], PaneStack::single(PaneSlot::Inspector));
    }

    #[test]
    fn column_reordering_before_and_after_column() {
        let mut dock = DockLayoutState::new_in_memory();

        // Move Inspector before column 0 (Sidebar)
        assert!(dock.apply_drop(PaneSlot::Inspector, DockDropTarget::BeforeColumn(0)));
        assert_eq!(
            dock.simple_three_column_order(),
            Some([PaneSlot::Inspector, PaneSlot::Sidebar, PaneSlot::ItemList])
        );

        // No-op: Inspector before column 1 (already before Sidebar)
        assert!(!dock.apply_drop(PaneSlot::Inspector, DockDropTarget::BeforeColumn(1)));

        // Move Inspector after column 2 (ItemList)
        assert!(dock.apply_drop(PaneSlot::Inspector, DockDropTarget::AfterColumn(2)));
        assert_eq!(
            dock.simple_three_column_order(),
            Some([PaneSlot::Sidebar, PaneSlot::ItemList, PaneSlot::Inspector])
        );

        // Move Sidebar after column 1 (ItemList)
        assert!(dock.apply_drop(PaneSlot::Sidebar, DockDropTarget::AfterColumn(1)));
        assert_eq!(
            dock.simple_three_column_order(),
            Some([PaneSlot::ItemList, PaneSlot::Sidebar, PaneSlot::Inspector])
        );
    }

    #[test]
    fn undo_history_and_reset_restore_previous_layouts() {
        let mut dock = DockLayoutState::new_in_memory();
        assert!(!dock.can_undo());
        assert!(!dock.undo());

        // Step 1: stack Inspector onto Sidebar
        assert!(dock.apply_drop(
            PaneSlot::Inspector,
            DockDropTarget::StackTab { col: 0, stack: 0 }
        ));
        assert!(dock.can_undo());
        assert_eq!(dock.history_len(), 1);

        // Step 2: split ItemList below the stacked column
        assert!(dock.apply_drop(
            PaneSlot::ItemList,
            DockDropTarget::SplitBelow { col: 0, stack: 0 }
        ));
        assert_eq!(dock.columns.len(), 1);
        assert_eq!(dock.history_len(), 2);

        // Step 3: reset pushes undo snapshot and returns to Standard
        let _ = dock.reset();
        assert_eq!(
            dock.simple_three_column_order(),
            Some([PaneSlot::Sidebar, PaneSlot::ItemList, PaneSlot::Inspector])
        );
        assert_eq!(dock.history_len(), 3);

        // Undo Step 3 -> back to 1-column split+stack layout
        assert!(dock.undo());
        assert_eq!(dock.columns.len(), 1);
        assert_eq!(dock.columns[0].len(), 2);

        // Undo Step 2 -> back to 2-column stacked layout
        assert!(dock.undo());
        assert_eq!(dock.columns.len(), 2);
        assert_eq!(dock.columns[0][0].panes, vec![PaneSlot::Sidebar, PaneSlot::Inspector]);

        // Undo Step 1 -> back to Standard
        assert!(dock.undo());
        assert_eq!(
            dock.simple_three_column_order(),
            Some([PaneSlot::Sidebar, PaneSlot::ItemList, PaneSlot::Inspector])
        );
        assert!(!dock.can_undo());

        // Verify undo history caps at MAX_LAYOUT_HISTORY
        for i in 0..(MAX_LAYOUT_HISTORY + 10) {
            if i % 2 == 0 {
                assert!(dock.move_right(PaneSlot::Sidebar));
            } else {
                assert!(dock.move_left(PaneSlot::Sidebar));
            }
        }
        assert_eq!(dock.history_len(), MAX_LAYOUT_HISTORY);
    }

    #[test]
    fn json_persistence_round_trip_and_legacy_v1_migration() {
        // Round-trip a complex v2 layout with tab stacks and vertical splits
        let mut dock = DockLayoutState::new_in_memory();
        assert!(dock.apply_drop(
            PaneSlot::Inspector,
            DockDropTarget::StackTab { col: 0, stack: 0 }
        ));
        assert!(dock.activate_stack_tab(0, 0, PaneSlot::Sidebar));
        assert!(dock.apply_drop(
            PaneSlot::ItemList,
            DockDropTarget::SplitBelow { col: 0, stack: 0 }
        ));
        let json = dock.to_json();
        let parsed = DockLayoutState::from_json(&json).expect("v2 layout should parse");
        assert_eq!(parsed, dock.columns);

        // Legacy v1 `order` migration
        let legacy_json = r#"{
            "version": 1,
            "order": ["inspector", "itemList", "sidebar"]
        }"#;
        let migrated = DockLayoutState::from_json(legacy_json).expect("v1 layout should migrate");
        assert_eq!(
            migrated,
            vec![
                vec![PaneStack::single(PaneSlot::Inspector)],
                vec![PaneStack::single(PaneSlot::ItemList)],
                vec![PaneStack::single(PaneSlot::Sidebar)],
            ]
        );

        // Reject duplicates, missing slots, or malformed JSON
        assert_eq!(
            DockLayoutState::from_json(r#"{"order":["sidebar","sidebar","inspector"]}"#),
            None
        );
        assert_eq!(
            DockLayoutState::from_json(r#"{"order":["sidebar","itemList"]}"#),
            None
        );
        assert_eq!(
            DockLayoutState::from_json(
                r#"{"version":2,"columns":[[{"panes":["sidebar","sidebar"],"active":"sidebar"}]]}"#
            ),
            None
        );
        assert_eq!(DockLayoutState::from_json("not json"), None);

        // Disk round-trip in temp dir (native desktop only)
        #[cfg(not(target_arch = "wasm32"))]
        {
            let unique = format!(
                "zinc_pane_layout_test_{}_{}.json",
                std::process::id(),
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map(|d| d.as_nanos())
                    .unwrap_or(0)
            );
            let temp_path = std::env::temp_dir().join(unique);
            let mut saved = DockLayoutState::load(Some(temp_path.clone()));
            assert!(saved.apply_drop(
                PaneSlot::Inspector,
                DockDropTarget::SplitBelow { col: 1, stack: 0 }
            ));
            saved.save().expect("save layout json");

            let reloaded = DockLayoutState::load(Some(temp_path.clone()));
            assert_eq!(reloaded.columns, saved.columns);
            let _ = std::fs::remove_file(&temp_path);
        }
    }

    #[test]
    fn item_pane_sections_dock_return_and_round_trip() {
        let abstract_slot = PaneSlot::Section(ItemSection::Abstract);
        let mut dock = DockLayoutState::new_in_memory();
        assert!(dock.section_slots().is_empty());
        assert!(!dock.return_section(ItemSection::Abstract));

        // Below the item list.
        assert!(dock.dock_section_below_item_list(ItemSection::Abstract));
        assert_eq!(
            dock.columns[1],
            vec![PaneStack::single(PaneSlot::ItemList), PaneStack::single(abstract_slot)]
        );
        assert_eq!(dock.section_slots(), vec![ItemSection::Abstract]);
        // The layout no longer counts as one of the plain three-column presets.
        assert!(dock.simple_three_column_order().is_none());
        // Docking again where it already is changes nothing.
        assert!(!dock.dock_section_below_item_list(ItemSection::Abstract));

        // A second section in its own column at the right edge.
        assert!(dock.dock_section_in_own_column(ItemSection::Tags));
        assert_eq!(dock.columns.len(), 4);
        assert_eq!(dock.columns[3], vec![PaneStack::single(PaneSlot::Section(ItemSection::Tags))]);

        // Saved and read back.
        let json = dock.to_json();
        assert!(json.contains("section:abstract"));
        assert_eq!(DockLayoutState::from_json(&json), Some(dock.columns.clone()));

        // Sections can sit next to or be dragged inside the layout like any pane.
        assert!(dock.apply_drop(
            PaneSlot::Section(ItemSection::Tags),
            DockDropTarget::StackTab { col: 1, stack: 1 }
        ));
        assert_eq!(dock.columns.len(), 3);
        assert_eq!(dock.columns[1][1].panes.len(), 2);

        // Closing a panel puts the section back in the item pane.
        assert!(dock.return_section(ItemSection::Abstract));
        assert_eq!(dock.section_slots(), vec![ItemSection::Tags]);
        assert!(dock.undo());
        assert_eq!(dock.section_slots().len(), 2);

        // Reset and presets put every section back.
        dock.reset();
        assert!(dock.section_slots().is_empty());
        assert_eq!(
            dock.simple_three_column_order(),
            Some([PaneSlot::Sidebar, PaneSlot::ItemList, PaneSlot::Inspector])
        );
        assert!(dock.dock_section_in_own_column(ItemSection::Notes));
        dock.apply_preset(PaneLayoutPreset::InspectorLeft);
        assert!(dock.section_slots().is_empty());
    }

    #[test]
    fn layout_files_without_sections_still_load() {
        let old = "{\n  \"version\": 2,\n  \"columns\": [\n    [\n      { \"panes\": [\"sidebar\"], \"active\": \"sidebar\" }\n    ],\n    [\n      { \"panes\": [\"itemList\"], \"active\": \"itemList\" }\n    ],\n    [\n      { \"panes\": [\"inspector\"], \"active\": \"inspector\" }\n    ]\n  ]\n}\n";
        let cols = DockLayoutState::from_json(old).expect("old layout loads");
        assert_eq!(cols, columns_from_order(PaneSlot::DEFAULT_ORDER));
        // A layout with an unknown section id is ignored as a whole rather than half applied.
        let bad = old.replace("\"inspector\"], \"active\": \"inspector\"", "\"inspector\", \"section:nope\"], \"active\": \"inspector\"");
        assert!(DockLayoutState::from_json(&bad).is_none());
        // The main panes may not go missing.
        let missing = old.replace("\"itemList\"", "\"section:tags\"");
        assert!(DockLayoutState::from_json(&missing).is_none());
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn pane_layout_path_uses_cross_platform_config_dir() {
        assert_eq!(pane_layout_path(true), None);
        let path = pane_layout_path(false).expect("non-demo path");
        assert_eq!(
            path.file_name().and_then(|s| s.to_str()),
            Some("pane-layout.json")
        );
        assert_eq!(
            path.parent(),
            Some(zn_ui_theme::platform::app_config_dir().as_path())
        );
    }
}
