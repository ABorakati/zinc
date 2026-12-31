//! The movable sections of the left sidebar (Library, Saved Searches, ...), their default order and
//! how a saved order is merged with the sections the app knows about. Tags is not one of them: it
//! has a pane of its own at the bottom of the sidebar.

use gpui::Context;

use crate::backend::AppState;
use crate::types::LibraryView;
use zn_db::db::libraries::Library;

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

    pub const fn msg_id(self) -> zn_i18n::MsgId {
        use zn_i18n::MsgId;
        match self {
            Self::Library => MsgId::SidebarLibrary,
            Self::SavedSearches => MsgId::SidebarSavedSearches,
            Self::Collections => MsgId::SidebarCollections,
            Self::GroupLibraries => MsgId::SidebarGroupLibraries,
        }
    }

    pub fn display_label(self) -> gpui::SharedString {
        zn_ui_theme::tr(self.msg_id())
    }

    pub fn label(self) -> &'static str {
        self.msg_id().english()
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

    pub fn is_group_hidden(&self, group: &Library) -> bool {
        group.group_id.is_some_and(|id| self.hidden_groups.contains(&id))
    }

    fn is_library_open(&self, library_id: i64) -> bool {
        self.library_id == library_id || self.selected_views.iter().any(|(id, _)| *id == library_id)
    }

    /// The groups in the sidebar. A hidden one is there only while it is open, or if hidden groups are shown.
    pub fn shown_groups(&self) -> impl Iterator<Item = &Library> {
        let groups = self.libraries.iter().filter(|l| l.id != 1 && !l.removed);
        groups.filter(|l| self.show_hidden_groups || !self.is_group_hidden(l) || self.is_library_open(l.id))
    }

    /// Hide a group in the sidebar, or show it again. A group that leaves the list is closed: if nothing else is
    /// selected, My Library opens.
    pub fn toggle_group_hidden(&mut self, library_id: i64, cx: &mut Context<Self>) {
        let Some(group_id) = self.libraries.iter().find(|l| l.id == library_id).and_then(|l| l.group_id) else {
            return;
        };
        if let Some(place) = self.hidden_groups.iter().position(|id| *id == group_id) {
            self.hidden_groups.remove(place);
        } else {
            self.hidden_groups.push(group_id);
            if !self.show_hidden_groups {
                while let Some((id, view)) = self.selected_views.iter().find(|(id, _)| *id == library_id).cloned() {
                    self.toggle_select_view(id, view, cx);
                }
                if self.library_id == library_id {
                    self.switch_library(1, LibraryView::MyLibrary, cx);
                }
            }
        }
        self.save_prefs_now();
        cx.notify();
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
