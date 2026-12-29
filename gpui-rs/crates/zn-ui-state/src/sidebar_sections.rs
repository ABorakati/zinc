//! The movable sections of the left sidebar (Library, Saved Searches, ...), their default order and
//! how a saved order is merged with the sections the app knows about. Tags is not one of them: it
//! has a pane of its own at the bottom of the sidebar.

use gpui::Context;

use crate::backend::AppState;

/// One movable section of the left sidebar.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SidebarSection {
    Library,
    SavedSearches,
    Collections,
    GroupLibraries,
}

impl SidebarSection {
    /// Default top-to-bottom order.
    pub const DEFAULT_ORDER: [SidebarSection; 4] = [
        SidebarSection::Library,
        SidebarSection::SavedSearches,
        SidebarSection::Collections,
        SidebarSection::GroupLibraries,
    ];

    /// Stable id, as stored in the preferences.
    pub const fn id(self) -> &'static str {
        match self {
            Self::Library => "library",
            Self::SavedSearches => "saved-searches",
            Self::Collections => "collections",
            Self::GroupLibraries => "group-libraries",
        }
    }

    pub const fn label(self) -> &'static str {
        match self {
            Self::Library => "Library",
            Self::SavedSearches => "Saved Searches",
            Self::Collections => "Collections",
            Self::GroupLibraries => "Group Libraries",
        }
    }
}

/// Drag payload of a sidebar section.
#[derive(Debug, Clone, Copy)]
pub struct DragSidebarSectionPayload(pub SidebarSection);

/// Merge a saved order with the sections the app knows: unknown ids and repeats are dropped,
/// sections missing from the saved order are appended in their default order.
pub fn merge_sidebar_order(saved: &[String]) -> Vec<SidebarSection> {
    let known = saved
        .iter()
        .filter_map(|id| SidebarSection::DEFAULT_ORDER.into_iter().find(|s| s.id() == id));
    let mut out = Vec::with_capacity(SidebarSection::DEFAULT_ORDER.len());
    for section in known.chain(SidebarSection::DEFAULT_ORDER) {
        if !out.contains(&section) {
            out.push(section);
        }
    }
    out
}

/// Ids to store in the preferences. An empty list means the default order.
pub fn sidebar_order_to_ids(order: &[SidebarSection]) -> Vec<String> {
    if order == SidebarSection::DEFAULT_ORDER {
        return Vec::new();
    }
    order.iter().map(|s| s.id().to_owned()).collect()
}

impl AppState {
    /// The sections the sidebar shows, top to bottom. Group Libraries is left out without a group.
    pub fn shown_sidebar_sections(&self) -> Vec<SidebarSection> {
        let groups = self.libraries.iter().any(|l| l.id != 1 && !l.removed);
        let order = self.sidebar_section_order.iter().copied();
        order.filter(|s| groups || *s != SidebarSection::GroupLibraries).collect()
    }

    /// Move `section` to the place of `target`, and save the order. The sections in between shift
    /// by one.
    pub fn move_sidebar_section(
        &mut self,
        section: SidebarSection,
        target: SidebarSection,
        cx: &mut Context<Self>,
    ) {
        let place = |s| self.sidebar_section_order.iter().position(|o| *o == s);
        let (Some(from), Some(to)) = (place(section), place(target)) else {
            return;
        };
        if from == to {
            return;
        }
        self.sidebar_section_order.remove(from);
        self.sidebar_section_order.insert(to, section);
        self.save_prefs_now();
        cx.notify();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use SidebarSection::*;

    #[test]
    fn a_saved_order_is_merged_with_the_known_sections() {
        assert_eq!(merge_sidebar_order(&[]), SidebarSection::DEFAULT_ORDER);
        let saved = ["group-libraries", "bogus", "library", "group-libraries"].map(str::to_owned);
        assert_eq!(
            merge_sidebar_order(&saved),
            [GroupLibraries, Library, SavedSearches, Collections]
        );
    }

    #[test]
    fn the_default_order_is_stored_as_nothing() {
        assert!(sidebar_order_to_ids(&SidebarSection::DEFAULT_ORDER).is_empty());
        let order = [Collections, Library, GroupLibraries, SavedSearches];
        assert_eq!(merge_sidebar_order(&sidebar_order_to_ids(&order)), order);
    }

    #[test]
    fn preference_files_without_a_sidebar_order_still_load() {
        let mut v = serde_json::to_value(crate::types::PersistedPrefs::default()).unwrap();
        v.as_object_mut().unwrap().remove("sidebar_section_order").unwrap();
        let prefs: crate::types::PersistedPrefs = serde_json::from_value(v).unwrap();
        assert!(prefs.sidebar_section_order.is_empty());
    }
}
