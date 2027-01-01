//! Which entries the item right-click menu shows at the top level, which sit inside its "More"
//! submenu, and in what order. Settings > General > Item menu edits the layout; the list builds the
//! menu from it (`zn_ui_list::item_context_menu`). Saved with the other preferences.

use std::collections::BTreeMap;

use gpui::Context;

use crate::backend::AppState;

/// One entry (or one small family of entries, such as "Mark as Read / Unread") of the item menu.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ItemMenuEntry {
    Open,
    OpenWith,
    ShowFile,
    Locate,
    References,
    AddNote,
    AddAttachment,
    /// Only there while AI Chat is on.
    AddToAiChat,
    FindFullText,
    FindReferenceUpdates,
    RetrieveMetadata,
    FileTools,
    AddToCollection,
    ShowInCollection,
    MyPublications,
    RemoveFromCollection,
    DuplicateItem,
    CopyTo,
    CreateParent,
    MergeItems,
    MarkRead,
    Star,
    CopyCitation,
    CopyBibliography,
    QuickCopy,
    CopyDoi,
    CopyLink,
    CitationKey,
    CreateBibliography,
    Export,
    StorageFolder,
    PluginActions,
    Trash,
}

impl ItemMenuEntry {
    /// Every entry in the order the menu starts with.
    pub const ALL: &'static [ItemMenuEntry] = &[
        Self::Open,
        Self::OpenWith,
        Self::ShowFile,
        Self::Locate,
        Self::References,
        Self::AddNote,
        Self::AddAttachment,
        Self::AddToAiChat,
        Self::FindFullText,
        Self::FindReferenceUpdates,
        Self::RetrieveMetadata,
        Self::FileTools,
        Self::AddToCollection,
        Self::ShowInCollection,
        Self::MyPublications,
        Self::RemoveFromCollection,
        Self::DuplicateItem,
        Self::CopyTo,
        Self::CreateParent,
        Self::MergeItems,
        Self::MarkRead,
        Self::Star,
        Self::CopyCitation,
        Self::CopyBibliography,
        Self::QuickCopy,
        Self::CopyDoi,
        Self::CopyLink,
        Self::CitationKey,
        Self::CreateBibliography,
        Self::Export,
        Self::StorageFolder,
        Self::PluginActions,
        Self::Trash,
    ];

    /// The name stored in the preferences file.
    pub fn id(self) -> &'static str {
        match self {
            Self::Open => "open",
            Self::OpenWith => "open_with",
            Self::ShowFile => "show_file",
            Self::Locate => "locate",
            Self::References => "references",
            Self::AddNote => "add_note",
            Self::AddAttachment => "add_attachment",
            Self::AddToAiChat => "add_to_ai_chat",
            Self::FindFullText => "find_full_text",
            Self::FindReferenceUpdates => "find_reference_updates",
            Self::RetrieveMetadata => "retrieve_metadata",
            Self::FileTools => "file_tools",
            Self::AddToCollection => "add_to_collection",
            Self::ShowInCollection => "show_in_collection",
            Self::MyPublications => "my_publications",
            Self::RemoveFromCollection => "remove_from_collection",
            Self::DuplicateItem => "duplicate_item",
            Self::CopyTo => "copy_to",
            Self::CreateParent => "create_parent",
            Self::MergeItems => "merge_items",
            Self::MarkRead => "mark_read",
            Self::Star => "star",
            Self::CopyCitation => "copy_citation",
            Self::CopyBibliography => "copy_bibliography",
            Self::QuickCopy => "quick_copy",
            Self::CopyDoi => "copy_doi",
            Self::CopyLink => "copy_link",
            Self::CitationKey => "citation_key",
            Self::CreateBibliography => "create_bibliography",
            Self::Export => "export",
            Self::StorageFolder => "storage_folder",
            Self::PluginActions => "plugin_actions",
            Self::Trash => "trash",
        }
    }

    pub fn from_id(id: &str) -> Option<Self> {
        Self::ALL.iter().copied().find(|e| e.id() == id)
    }

    /// Canonical message id for Settings' entry list.
    pub fn msg_id(self) -> zn_i18n::MsgId {
        use zn_i18n::MsgId;
        match self {
            Self::Open => MsgId::ItemMenuMetaOpen,
            Self::OpenWith => MsgId::ItemMenuMetaOpenWith,
            Self::ShowFile => MsgId::ItemMenuShowFile,
            Self::Locate => MsgId::ItemMenuLocate,
            Self::References => MsgId::ReaderTabReferences,
            Self::AddNote => MsgId::ItemMenuAddNote,
            Self::AddAttachment => MsgId::ItemPaneAddAttachment,
            Self::AddToAiChat => MsgId::ItemMenuAddToAiChat,
            Self::FindFullText => MsgId::ItemPaneFindFullText,
            Self::FindReferenceUpdates => MsgId::ItemMenuFindReferenceUpdatesNoEllipsis,
            Self::RetrieveMetadata => MsgId::ItemMenuRetrieveMetadata,
            Self::FileTools => MsgId::ItemMenuMetaFileTools,
            Self::AddToCollection => MsgId::ItemMenuAddToCollection,
            Self::ShowInCollection => MsgId::ItemMenuMetaShowInCollection,
            Self::MyPublications => MsgId::SidebarMyPublications,
            Self::RemoveFromCollection => MsgId::ItemMenuRemoveFromCollection,
            Self::DuplicateItem => MsgId::ItemMenuDuplicateItem,
            Self::CopyTo => MsgId::ItemMenuCopyTo,
            Self::CreateParent => MsgId::ItemMenuMetaCreateParent,
            Self::MergeItems => MsgId::ChromeMergeItemsTitle,
            Self::MarkRead => MsgId::ItemMenuMetaMarkRead,
            Self::Star => MsgId::ItemMenuStarItem,
            Self::CopyCitation => MsgId::ItemMenuCopyCitation,
            Self::CopyBibliography => MsgId::ItemMenuCopyBibliography,
            Self::QuickCopy => MsgId::ItemMenuQuickCopyCitation,
            Self::CopyDoi => MsgId::ItemMenuCopyDoi,
            Self::CopyLink => MsgId::ItemMenuCopyLink,
            Self::CitationKey => MsgId::ItemMenuMetaCitekey,
            Self::CreateBibliography => MsgId::ItemMenuMetaCreateBib,
            Self::Export => MsgId::ItemMenuMetaExport,
            Self::StorageFolder => MsgId::ItemMenuMoveToStorageFolder,
            Self::PluginActions => MsgId::ItemMenuMetaPluginActions,
            Self::Trash => MsgId::ItemMenuMetaTrash,
        }
    }

    /// The localized display label for Settings.
    pub fn display_label(self) -> gpui::SharedString {
        zn_ui_theme::tr(self.msg_id())
    }

    /// The English name Settings shows for the entry.
    pub fn label(self) -> &'static str {
        match self {
            Self::References => "References",
            Self::FindReferenceUpdates => "Find Reference Updates",
            _ => self.msg_id().english(),
        }
    }

    /// Entries of one group sit together; a divider separates two neighbouring groups.
    pub fn group(self) -> u8 {
        match self {
            Self::Open | Self::OpenWith | Self::ShowFile | Self::Locate | Self::References => 0,
            Self::AddNote
            | Self::AddAttachment
            | Self::AddToAiChat
            | Self::FindFullText
            | Self::FindReferenceUpdates
            | Self::RetrieveMetadata
            | Self::FileTools => 1,
            Self::AddToCollection
            | Self::ShowInCollection
            | Self::MyPublications
            | Self::RemoveFromCollection
            | Self::DuplicateItem
            | Self::CopyTo
            | Self::CreateParent
            | Self::MergeItems => 2,
            Self::MarkRead | Self::Star => 3,
            Self::CopyCitation
            | Self::CopyBibliography
            | Self::QuickCopy
            | Self::CopyDoi
            | Self::CopyLink
            | Self::CitationKey
            | Self::CreateBibliography
            | Self::Export
            | Self::StorageFolder => 4,
            Self::PluginActions => 5,
            Self::Trash => 6,
        }
    }

    /// Whether the entry starts at the top level (the others start inside "More").
    pub fn default_on(self) -> bool {
        matches!(
            self,
            Self::Open
                | Self::OpenWith
                | Self::ShowFile
                | Self::AddNote
                | Self::AddAttachment
                | Self::AddToAiChat
                | Self::FindFullText
                | Self::FindReferenceUpdates
                | Self::RetrieveMetadata
                | Self::AddToCollection
                | Self::DuplicateItem
                | Self::CopyTo
                | Self::CreateParent
                | Self::CopyCitation
                | Self::CopyBibliography
                | Self::CreateBibliography
                | Self::Export
                | Self::Trash
        )
    }
}

/// The order of every entry and which of them are at the top level.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ItemMenuLayout {
    entries: Vec<(ItemMenuEntry, bool)>,
}

impl Default for ItemMenuLayout {
    fn default() -> Self {
        Self {
            entries: ItemMenuEntry::ALL
                .iter()
                .map(|&e| (e, e.default_on()))
                .collect(),
        }
    }
}

impl ItemMenuLayout {
    /// Every entry with its switch, in menu order.
    pub fn entries(&self) -> &[(ItemMenuEntry, bool)] {
        &self.entries
    }

    pub fn is_shown(&self, entry: ItemMenuEntry) -> bool {
        self.entries
            .iter()
            .find(|(e, _)| *e == entry)
            .is_some_and(|(_, on)| *on)
    }

    /// Entries shown at the top level, in order.
    pub fn top_level(&self) -> Vec<ItemMenuEntry> {
        self.entries
            .iter()
            .filter(|(_, on)| *on)
            .map(|(e, _)| *e)
            .collect()
    }

    /// Entries inside "More", in order.
    pub fn in_more(&self) -> Vec<ItemMenuEntry> {
        self.entries
            .iter()
            .filter(|(_, on)| !*on)
            .map(|(e, _)| *e)
            .collect()
    }

    pub fn is_default(&self) -> bool {
        *self == Self::default()
    }

    /// Show the entry at the top level or move it into "More". Returns whether anything changed.
    pub fn set_shown(&mut self, entry: ItemMenuEntry, shown: bool) -> bool {
        match self.entries.iter_mut().find(|(e, _)| *e == entry) {
            Some((_, on)) if *on != shown => {
                *on = shown;
                true
            }
            _ => false,
        }
    }

    /// Move the entry one place up (`delta < 0`) or down among the entries on its side of the
    /// menu (top level or "More"). Returns whether it moved.
    pub fn step(&mut self, entry: ItemMenuEntry, delta: i32) -> bool {
        self.step_among(entry, delta, |_| true)
    }

    /// [`Self::step`] past the entries that `listed` leaves out, which Settings does not show.
    fn step_among(
        &mut self,
        entry: ItemMenuEntry,
        delta: i32,
        listed: impl Fn(ItemMenuEntry) -> bool,
    ) -> bool {
        let Some(at) = self.entries.iter().position(|(e, _)| *e == entry) else {
            return false;
        };
        let side = self.entries[at].1;
        let neighbour = |(e, on): &(ItemMenuEntry, bool)| *on == side && listed(*e);
        let other = if delta < 0 {
            self.entries[..at].iter().rposition(neighbour)
        } else {
            self.entries[at + 1..]
                .iter()
                .position(neighbour)
                .map(|i| at + 1 + i)
        };
        match other {
            Some(other) => {
                self.entries.swap(at, other);
                true
            }
            None => false,
        }
    }

    /// The layout a preferences file describes: unknown names are dropped, entries the file
    /// does not know yet (added by a newer version) keep their default place and switch.
    pub fn from_prefs(order: &[String], switches: &BTreeMap<String, bool>) -> Self {
        let mut entries: Vec<(ItemMenuEntry, bool)> = Vec::new();
        for id in order {
            if let Some(e) = ItemMenuEntry::from_id(id) {
                if !entries.iter().any(|(known, _)| *known == e) {
                    entries.push((e, e.default_on()));
                }
            }
        }
        if entries.is_empty() {
            entries = Self::default().entries;
        } else {
            for (i, &e) in ItemMenuEntry::ALL.iter().enumerate() {
                if entries.iter().any(|(known, _)| *known == e) {
                    continue;
                }
                // Right after the entry that comes before it by default, else first.
                let at = ItemMenuEntry::ALL[..i]
                    .iter()
                    .rev()
                    .find_map(|prev| entries.iter().position(|(known, _)| known == prev))
                    .map_or(0, |p| p + 1);
                entries.insert(at, (e, e.default_on()));
            }
        }
        for (e, on) in &mut entries {
            if let Some(&saved) = switches.get(e.id()) {
                *on = saved;
            }
        }
        Self { entries }
    }

    /// What goes into the preferences file: the order (empty for the default) and the switches
    /// that differ from the defaults.
    pub fn to_prefs(&self) -> (Vec<String>, BTreeMap<String, bool>) {
        let order_is_default = self
            .entries
            .iter()
            .map(|(e, _)| *e)
            .eq(ItemMenuEntry::ALL.iter().copied());
        let order = if order_is_default {
            Vec::new()
        } else {
            self.entries
                .iter()
                .map(|(e, _)| e.id().to_owned())
                .collect()
        };
        let switches = self
            .entries
            .iter()
            .filter(|(e, on)| *on != e.default_on())
            .map(|(e, on)| (e.id().to_owned(), *on))
            .collect();
        (order, switches)
    }
}

impl AppState {
    /// Show an item menu entry at the top level (`true`) or inside "More" (`false`), and save.
    pub fn set_item_menu_entry_shown(
        &mut self,
        entry: ItemMenuEntry,
        shown: bool,
        cx: &mut Context<Self>,
    ) {
        if self.item_menu.set_shown(entry, shown) {
            self.save_prefs_now();
            cx.notify();
        }
    }

    /// Move an item menu entry up or down on its side of the menu, and save.
    pub fn move_item_menu_entry(
        &mut self,
        entry: ItemMenuEntry,
        delta: i32,
        cx: &mut Context<Self>,
    ) {
        let chat = self.ai_chat.enabled;
        if self
            .item_menu
            .step_among(entry, delta, |e| chat || e != ItemMenuEntry::AddToAiChat)
        {
            self.save_prefs_now();
            cx.notify();
        }
    }

    /// Back to the menu Zinc starts with, and save.
    pub fn restore_default_item_menu(&mut self, cx: &mut Context<Self>) {
        if !self.item_menu.is_default() {
            self.item_menu = ItemMenuLayout::default();
            self.save_prefs_now();
            cx.notify();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_layout_round_trips_as_empty_prefs() {
        let layout = ItemMenuLayout::default();
        let (order, switches) = layout.to_prefs();
        assert!(order.is_empty() && switches.is_empty());
        assert_eq!(ItemMenuLayout::from_prefs(&order, &switches), layout);
    }

    #[test]
    fn changes_round_trip_and_unknown_names_are_dropped() {
        let mut layout = ItemMenuLayout::default();
        assert!(layout.set_shown(ItemMenuEntry::MarkRead, true));
        assert!(layout.set_shown(ItemMenuEntry::Export, false));
        assert!(layout.step(ItemMenuEntry::Export, -1));
        let (mut order, switches) = layout.to_prefs();
        order.push("no_such_entry".into());
        assert_eq!(ItemMenuLayout::from_prefs(&order, &switches), layout);
    }

    #[test]
    fn a_new_entry_keeps_its_default_place() {
        let order: Vec<String> = ItemMenuEntry::ALL
            .iter()
            .filter(|e| **e != ItemMenuEntry::Star)
            .map(|e| e.id().to_owned())
            .collect();
        let layout = ItemMenuLayout::from_prefs(&order, &BTreeMap::new());
        assert_eq!(layout, ItemMenuLayout::default());
    }
}
