use std::path::PathBuf;

/// The three main dockable panes in the Library workspace.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PaneSlot {
    Sidebar,
    ItemList,
    Inspector,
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
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim() {
            "sidebar" => Some(Self::Sidebar),
            "itemList" | "item_list" | "items" => Some(Self::ItemList),
            "inspector" | "itemPane" => Some(Self::Inspector),
            _ => None,
        }
    }

    pub const fn label(self) -> &'static str {
        match self {
            Self::Sidebar => "Sidebar",
            Self::ItemList => "Items",
            Self::Inspector => "Inspector",
        }
    }

    pub const fn icon(self) -> &'static str {
        match self {
            Self::Sidebar => "panel-left",
            Self::ItemList => "list",
            Self::Inspector => "panel-right",
        }
    }
}

/// Curated workspace layout presets for the 3-pane Quiet Paper shell.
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

/// Persistent state for dockable 3-pane workspace ordering and layout-edit mode.
#[derive(Debug, Clone)]
pub struct DockLayoutState {
    pub order: [PaneSlot; 3],
    pub edit_mode: bool,
    path: Option<PathBuf>,
}

impl Default for DockLayoutState {
    fn default() -> Self {
        Self::new_in_memory()
    }
}

/// Resolve `%APPDATA%/zotero-next-gpui/pane-layout.json` (in-memory `None` in demo mode).
pub fn pane_layout_path(is_demo: bool) -> Option<PathBuf> {
    if is_demo {
        return None;
    }
    #[cfg(windows)]
    if let Ok(appdata) = std::env::var("APPDATA") {
        if !appdata.trim().is_empty() {
            return Some(
                PathBuf::from(appdata)
                    .join("zotero-next-gpui")
                    .join("pane-layout.json"),
            );
        }
    }
    #[cfg(not(windows))]
    {
        if let Ok(xdg) = std::env::var("XDG_CONFIG_HOME") {
            if !xdg.trim().is_empty() {
                return Some(
                    PathBuf::from(xdg)
                        .join("zotero-next-gpui")
                        .join("pane-layout.json"),
                );
            }
        }
        if let Ok(home) = std::env::var("HOME") {
            if !home.trim().is_empty() {
                return Some(
                    PathBuf::from(home)
                        .join(".config")
                        .join("zotero-next-gpui")
                        .join("pane-layout.json"),
                );
            }
        }
    }
    None
}

impl DockLayoutState {
    pub fn new(is_demo: bool) -> Self {
        Self::load(pane_layout_path(is_demo))
    }

    pub fn new_in_memory() -> Self {
        Self {
            order: PaneSlot::DEFAULT_ORDER,
            edit_mode: false,
            path: None,
        }
    }

    pub fn load(path: Option<PathBuf>) -> Self {
        let mut st = Self::new_in_memory();
        if let Some(ref p) = path {
            if let Ok(raw) = std::fs::read_to_string(p) {
                if let Some(order) = Self::from_json(&raw) {
                    st.order = order;
                }
            }
        }
        st.path = path;
        st
    }

    pub fn save(&self) -> std::io::Result<()> {
        let Some(ref path) = self.path else {
            return Ok(());
        };
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        std::fs::write(path, self.to_json())
    }

    pub fn to_json(&self) -> String {
        format!(
            "{{\n  \"version\": 1,\n  \"order\": [\"{}\", \"{}\", \"{}\"]\n}}\n",
            self.order[0].id(),
            self.order[1].id(),
            self.order[2].id(),
        )
    }

    pub fn from_json(raw: &str) -> Option<[PaneSlot; 3]> {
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

    pub fn swap_slots(&mut self, a: PaneSlot, b: PaneSlot) -> bool {
        if a == b {
            return false;
        }
        let Some(ia) = self.order.iter().position(|&s| s == a) else {
            return false;
        };
        let Some(ib) = self.order.iter().position(|&s| s == b) else {
            return false;
        };
        self.order.swap(ia, ib);
        let _ = self.save();
        true
    }

    pub fn move_left(&mut self, slot: PaneSlot) -> bool {
        let Some(idx) = self.order.iter().position(|&s| s == slot) else {
            return false;
        };
        if idx == 0 {
            return false;
        }
        let neighbor = self.order[idx - 1];
        self.swap_slots(slot, neighbor)
    }

    pub fn move_right(&mut self, slot: PaneSlot) -> bool {
        let Some(idx) = self.order.iter().position(|&s| s == slot) else {
            return false;
        };
        if idx + 1 >= self.order.len() {
            return false;
        }
        let neighbor = self.order[idx + 1];
        self.swap_slots(slot, neighbor)
    }

    pub fn apply_preset(&mut self, preset: PaneLayoutPreset) -> PresetPaneEffect {
        let effect = match preset {
            PaneLayoutPreset::Standard => {
                self.order = [PaneSlot::Sidebar, PaneSlot::ItemList, PaneSlot::Inspector];
                PresetPaneEffect {
                    left_open: Some(true),
                    right_open: Some(true),
                    sidebar_width: Some(244.0),
                    itempane_width: Some(390.0),
                }
            }
            PaneLayoutPreset::InspectorLeft => {
                self.order = [PaneSlot::Inspector, PaneSlot::ItemList, PaneSlot::Sidebar];
                PresetPaneEffect {
                    left_open: Some(true),
                    right_open: Some(true),
                    sidebar_width: None,
                    itempane_width: None,
                }
            }
            PaneLayoutPreset::LeftStack => {
                self.order = [PaneSlot::Sidebar, PaneSlot::Inspector, PaneSlot::ItemList];
                PresetPaneEffect {
                    left_open: Some(true),
                    right_open: Some(true),
                    sidebar_width: None,
                    itempane_width: None,
                }
            }
            PaneLayoutPreset::FocusList => {
                self.order = [PaneSlot::Sidebar, PaneSlot::ItemList, PaneSlot::Inspector];
                PresetPaneEffect {
                    left_open: Some(true),
                    right_open: Some(false),
                    sidebar_width: None,
                    itempane_width: None,
                }
            }
            PaneLayoutPreset::WideInspector => {
                self.order = [PaneSlot::Sidebar, PaneSlot::ItemList, PaneSlot::Inspector];
                PresetPaneEffect {
                    left_open: Some(true),
                    right_open: Some(true),
                    sidebar_width: Some(220.0),
                    itempane_width: Some(500.0),
                }
            }
        };
        let _ = self.save();
        effect
    }

    pub fn reset(&mut self) -> PresetPaneEffect {
        self.apply_preset(PaneLayoutPreset::Standard)
    }

    pub fn active_preset(
        &self,
        left_open: bool,
        right_open: bool,
        itempane_width: f32,
    ) -> Option<PaneLayoutPreset> {
        match self.order {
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
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn presets_apply_expected_order_and_effects() {
        let mut dock = DockLayoutState::new_in_memory();
        assert_eq!(
            dock.order,
            [PaneSlot::Sidebar, PaneSlot::ItemList, PaneSlot::Inspector]
        );

        let eff = dock.apply_preset(PaneLayoutPreset::InspectorLeft);
        assert_eq!(
            dock.order,
            [PaneSlot::Inspector, PaneSlot::ItemList, PaneSlot::Sidebar]
        );
        assert_eq!(eff.left_open, Some(true));
        assert_eq!(eff.right_open, Some(true));
        assert_eq!(
            dock.active_preset(true, true, 390.0),
            Some(PaneLayoutPreset::InspectorLeft)
        );

        let _ = dock.apply_preset(PaneLayoutPreset::LeftStack);
        assert_eq!(
            dock.order,
            [PaneSlot::Sidebar, PaneSlot::Inspector, PaneSlot::ItemList]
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
            dock.order,
            [PaneSlot::Sidebar, PaneSlot::ItemList, PaneSlot::Inspector]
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
            dock.order,
            [PaneSlot::ItemList, PaneSlot::Sidebar, PaneSlot::Inspector]
        );

        assert!(dock.move_left(PaneSlot::Inspector));
        assert_eq!(
            dock.order,
            [PaneSlot::ItemList, PaneSlot::Inspector, PaneSlot::Sidebar]
        );

        assert!(dock.swap_slots(PaneSlot::ItemList, PaneSlot::Sidebar));
        assert_eq!(
            dock.order,
            [PaneSlot::Sidebar, PaneSlot::Inspector, PaneSlot::ItemList]
        );
    }

    #[test]
    fn json_persistence_round_trip_and_invalid_rejection() {
        let mut dock = DockLayoutState::new_in_memory();
        dock.apply_preset(PaneLayoutPreset::InspectorLeft);
        let json = dock.to_json();
        assert_eq!(
            DockLayoutState::from_json(&json),
            Some([PaneSlot::Inspector, PaneSlot::ItemList, PaneSlot::Sidebar])
        );

        // Reject duplicates or missing slots
        assert_eq!(
            DockLayoutState::from_json(r#"{"order":["sidebar","sidebar","inspector"]}"#),
            None
        );
        assert_eq!(
            DockLayoutState::from_json(r#"{"order":["sidebar","itemList"]}"#),
            None
        );
        assert_eq!(DockLayoutState::from_json("not json"), None);

        // Disk round-trip in temp dir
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
        saved.apply_preset(PaneLayoutPreset::LeftStack);
        saved.save().expect("save layout json");

        let reloaded = DockLayoutState::load(Some(temp_path.clone()));
        assert_eq!(
            reloaded.order,
            [PaneSlot::Sidebar, PaneSlot::Inspector, PaneSlot::ItemList]
        );
        let _ = std::fs::remove_file(&temp_path);
    }
}
