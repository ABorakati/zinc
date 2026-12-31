//! The movable sections of the item pane (Details, Abstract, Files, ...), their default order and
//! how a saved order is merged with the sections the app knows about.

use gpui::{Context, SharedString};

use crate::ChildSummary;
use crate::backend::AppState;

/// One movable section of the item pane.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ItemSection {
    Info,
    Abstract,
    Notes,
    Attachments,
    /// The files in which assistants keep their notes. Shown only with [`AppState::agent_files_section`].
    AgentFiles,
    Collections,
    Tags,
    Related,
}

impl ItemSection {
    /// Default top-to-bottom order.
    pub const DEFAULT_ORDER: [ItemSection; 8] = [
        ItemSection::Info,
        ItemSection::Abstract,
        ItemSection::Attachments,
        ItemSection::AgentFiles,
        ItemSection::Notes,
        ItemSection::Collections,
        ItemSection::Tags,
        ItemSection::Related,
    ];

    /// Stable id. It matches the id used for the section's collapsed state and its tab.
    pub const fn id(self) -> &'static str {
        match self {
            Self::Info => "info",
            Self::Abstract => "abstract",
            Self::Notes => "notes",
            Self::Attachments => "attachments",
            Self::AgentFiles => "agent-files",
            Self::Collections => "collections",
            Self::Tags => "tags",
            Self::Related => "related",
        }
    }

    /// Id used when the section is a pane of its own in the window layout.
    pub const fn pane_id(self) -> &'static str {
        match self {
            Self::Info => "section:info",
            Self::Abstract => "section:abstract",
            Self::Notes => "section:notes",
            Self::Attachments => "section:attachments",
            Self::AgentFiles => "section:agent-files",
            Self::Collections => "section:collections",
            Self::Tags => "section:tags",
            Self::Related => "section:related",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        let raw = raw.trim();
        let raw = raw.strip_prefix("section:").unwrap_or(raw);
        Self::DEFAULT_ORDER.iter().copied().find(|s| s.id() == raw)
    }

    /// Plain-language name shown on pane headers and menus.
    pub const fn label(self) -> &'static str {
        match self {
            Self::Info => "Details",
            Self::Abstract => "Abstract",
            Self::Notes => "Notes",
            Self::Attachments => "Attachments",
            Self::AgentFiles => "AI notes",
            Self::Collections => "Collections",
            Self::Tags => "Tags",
            Self::Related => "Related",
        }
    }

    /// Translated pane header / menu label.
    pub fn label_tr(self) -> gpui::SharedString {
        use zn_i18n::MsgId;
        zn_ui_theme::tr(match self {
            Self::Info => MsgId::ItemPaneTabDetails,
            Self::Abstract => MsgId::ItemPaneSecAbstract,
            Self::Notes => MsgId::ItemPaneSecNotes,
            Self::Attachments => MsgId::ItemPaneSecAttachments,
            Self::AgentFiles => MsgId::ItemPaneSecAiNotes,
            Self::Collections => MsgId::SidebarCollections,
            Self::Tags => MsgId::ItemPaneSecTags,
            Self::Related => MsgId::ItemPaneSecRelated,
        })
    }

    pub const fn icon(self) -> &'static str {
        match self {
            Self::Info => "info",
            Self::Abstract => "align-left",
            Self::Notes => "sticky-note",
            Self::Attachments => "paperclip",
            Self::AgentFiles => "sparkles",
            Self::Collections => "library",
            Self::Tags => "tag",
            Self::Related => "link-2",
        }
    }
}

/// Merge a saved order (ids as stored in the preferences) with the sections the app knows:
/// unknown ids and repeats are dropped, sections missing from the saved order are appended in
/// their default order. An order saved before there were agent files gets them after the attachments.
pub fn merge_section_order(saved: &[String]) -> Vec<ItemSection> {
    let mut out: Vec<ItemSection> = Vec::with_capacity(ItemSection::DEFAULT_ORDER.len());
    for raw in saved {
        if let Some(s) = ItemSection::DEFAULT_ORDER.iter().copied().find(|s| s.id() == raw.trim()) {
            if !out.contains(&s) {
                out.push(s);
            }
        }
    }
    let new = !out.contains(&ItemSection::AgentFiles);
    for s in ItemSection::DEFAULT_ORDER {
        if !out.contains(&s) {
            out.push(s);
        }
    }
    if new {
        put_agent_files_after_attachments(&mut out);
    }
    out
}

fn put_agent_files_after_attachments(order: &mut Vec<ItemSection>) {
    order.retain(|s| *s != ItemSection::AgentFiles);
    let after = order.iter().position(|s| *s == ItemSection::Attachments).map_or(order.len(), |i| i + 1);
    order.insert(after, ItemSection::AgentFiles);
}

/// Ids to store in the preferences. An empty list means the default order.
pub fn section_order_to_ids(order: &[ItemSection]) -> Vec<String> {
    if order == ItemSection::DEFAULT_ORDER {
        return Vec::new();
    }
    order.iter().map(|s| s.id().to_owned()).collect()
}

/// Move `section` so it sits right before `before` (or at the end when `before` is `None`).
/// Returns `false` when nothing changes.
pub fn move_section_before(
    order: &mut Vec<ItemSection>,
    section: ItemSection,
    before: Option<ItemSection>,
) -> bool {
    if before == Some(section) {
        return false;
    }
    let Some(from) = order.iter().position(|s| *s == section) else {
        return false;
    };
    let mut next = order.clone();
    next.remove(from);
    let at = match before {
        Some(b) => match next.iter().position(|s| *s == b) {
            Some(i) => i,
            None => return false,
        },
        None => next.len(),
    };
    next.insert(at, section);
    if next == *order {
        return false;
    }
    *order = next;
    true
}

/// Move `section` one place up (`delta < 0`) or down (`delta > 0`) among `visible` sections
/// (sections shown in the item pane), skipping sections shown elsewhere.
pub fn step_section(
    order: &mut Vec<ItemSection>,
    visible: &[ItemSection],
    section: ItemSection,
    delta: i32,
) -> bool {
    let shown: Vec<ItemSection> = order.iter().copied().filter(|s| visible.contains(s)).collect();
    let Some(pos) = shown.iter().position(|s| *s == section) else {
        return false;
    };
    let target = pos as i32 + delta.signum();
    if target < 0 || target as usize >= shown.len() {
        return false;
    }
    if delta < 0 {
        let before = shown[target as usize];
        move_section_before(order, section, Some(before))
    } else {
        // Place after the next visible section: before whatever follows it, or at the end.
        let after = shown[target as usize];
        let after_pos = order.iter().position(|s| *s == after).unwrap_or(0);
        let before = order.get(after_pos + 1).copied();
        move_section_before(order, section, before)
    }
}

impl AppState {
    /// Whether the item pane shows this file under "AI notes" and not under "Attachments".
    pub fn is_shown_as_agent_file(&self, child: &ChildSummary) -> bool {
        self.agent_files_section && child.agent_file
    }

    fn has_agent_files_section(&self) -> bool {
        let detail = self.selected_detail.as_ref();
        detail.is_some_and(|d| d.children.iter().any(|c| self.is_shown_as_agent_file(c)))
    }

    /// The sections the item pane shows, top to bottom (those shown in panels of their own are
    /// left out).
    pub fn item_pane_sections(&self) -> Vec<ItemSection> {
        self.item_section_order
            .iter()
            .copied()
            .filter(|s| !self.detached_sections.contains(s))
            .filter(|s| *s != ItemSection::AgentFiles || self.has_agent_files_section())
            .collect()
    }

    /// Change the order. On a paper without agent files, their section is not shown: it then stays right after the
    /// attachments if it was there.
    fn reorder_sections(&mut self, change: impl FnOnce(&mut Vec<ItemSection>) -> bool) -> bool {
        let together = [ItemSection::Attachments, ItemSection::AgentFiles];
        let keep = !self.has_agent_files_section() && self.item_section_order.windows(2).any(|pair| pair == together);
        let changed = change(&mut self.item_section_order);
        if keep {
            put_agent_files_after_attachments(&mut self.item_section_order);
        }
        changed
    }

    /// Put `section` right before `before` (or last), and save the order.
    pub fn move_item_section_before(
        &mut self,
        section: ItemSection,
        before: Option<ItemSection>,
        cx: &mut Context<Self>,
    ) -> bool {
        if !self.reorder_sections(|order| move_section_before(order, section, before)) {
            return false;
        }
        self.save_prefs_now();
        cx.notify();
        true
    }

    /// Move `section` one place up or down among the sections the item pane shows.
    pub fn step_item_section(
        &mut self,
        section: ItemSection,
        delta: i32,
        cx: &mut Context<Self>,
    ) -> bool {
        let visible = self.item_pane_sections();
        if !self.reorder_sections(|order| step_section(order, &visible, section, delta)) {
            return false;
        }
        self.save_prefs_now();
        cx.notify();
        true
    }

    /// Back to the default section order.
    pub fn reset_item_section_order(&mut self, cx: &mut Context<Self>) {
        if self.item_section_order != ItemSection::DEFAULT_ORDER {
            self.item_section_order = ItemSection::DEFAULT_ORDER.to_vec();
            self.save_prefs_now();
            cx.notify();
        }
    }

    /// Carry out a choice from a section's "Move" menu.
    pub fn apply_section_move(&mut self, section: ItemSection, how: SectionMove, cx: &mut Context<Self>) {
        match how {
            SectionMove::Up => {
                self.step_item_section(section, -1, cx);
            }
            SectionMove::Down => {
                self.step_item_section(section, 1, cx);
            }
            SectionMove::To(dest) => self.request_section_move(section, dest, cx),
        }
    }

    /// Ask the window layout to show `section` in a panel of its own, or to take it back into the
    /// item pane.
    pub fn request_section_move(
        &mut self,
        section: ItemSection,
        dest: SectionDestination,
        cx: &mut Context<Self>,
    ) {
        self.pending_section_moves.push((section, dest));
        cx.notify();
    }
}

/// Where the item pane's "Move to" menu can send a section.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SectionDestination {
    /// A panel under the item list.
    BelowItemList,
    /// A panel of its own at the right edge of the window.
    OwnColumn,
    /// Back into the item pane.
    ItemPane,
}

/// A choice from a section's "Move" menu.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SectionMove {
    Up,
    Down,
    To(SectionDestination),
}

/// Drag payload used for every drag of an item pane section, whether it sits in the item pane or
/// in a panel of its own.
#[derive(Debug, Clone)]
pub struct DragSectionPayload {
    pub section: ItemSection,
    pub label: SharedString,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ids(order: &[ItemSection]) -> Vec<&'static str> {
        order.iter().map(|s| s.id()).collect()
    }

    #[test]
    fn empty_saved_order_gives_default() {
        assert_eq!(merge_section_order(&[]), ItemSection::DEFAULT_ORDER.to_vec());
    }

    #[test]
    fn merge_drops_unknown_and_repeats_and_appends_missing_in_default_order() {
        let saved: Vec<String> = ["tags", "bogus", "abstract", "tags", "info"]
            .iter()
            .map(|s| s.to_string())
            .collect();
        let merged = merge_section_order(&saved);
        assert_eq!(
            ids(&merged),
            vec!["tags", "abstract", "info", "attachments", "agent-files", "notes", "collections", "related"]
        );
    }

    #[test]
    fn an_older_order_gets_the_agent_files_after_the_attachments() {
        let saved = ["attachments", "info", "abstract", "notes", "collections", "tags", "related"];
        let merged = merge_section_order(&saved.map(str::to_owned));
        assert_eq!(ids(&merged)[..3], ["attachments", "agent-files", "info"]);
    }

    #[test]
    fn default_order_is_stored_as_nothing() {
        assert!(section_order_to_ids(&ItemSection::DEFAULT_ORDER).is_empty());
        let mut o = ItemSection::DEFAULT_ORDER.to_vec();
        assert!(move_section_before(&mut o, ItemSection::Tags, Some(ItemSection::Info)));
        let stored = section_order_to_ids(&o);
        assert_eq!(stored.len(), 8);
        assert_eq!(merge_section_order(&stored), o);
    }

    #[test]
    fn move_before_and_to_end() {
        let mut o = ItemSection::DEFAULT_ORDER.to_vec();
        assert!(!move_section_before(&mut o, ItemSection::Info, Some(ItemSection::Info)));
        assert!(!move_section_before(&mut o, ItemSection::Info, Some(ItemSection::Abstract)));
        assert!(move_section_before(&mut o, ItemSection::Related, Some(ItemSection::Abstract)));
        assert_eq!(o[1], ItemSection::Related);
        assert!(move_section_before(&mut o, ItemSection::Info, None));
        assert_eq!(*o.last().unwrap(), ItemSection::Info);
    }

    #[test]
    fn step_skips_sections_shown_elsewhere() {
        let mut o = ItemSection::DEFAULT_ORDER.to_vec();
        // Attachments is shown in its own panel, and the paper has no AI notes: neither is in the item pane.
        let hidden = [ItemSection::Attachments, ItemSection::AgentFiles];
        let visible: Vec<ItemSection> = o.iter().copied().filter(|s| !hidden.contains(s)).collect();
        // Notes moves up past the hidden sections, landing before Abstract's neighbour.
        assert!(step_section(&mut o, &visible, ItemSection::Notes, -1));
        let shown: Vec<_> = o.iter().copied().filter(|s| visible.contains(s)).collect();
        assert_eq!(shown[1], ItemSection::Notes);
        assert_eq!(shown[2], ItemSection::Abstract);
        // Cannot move the first section up or the last one down.
        assert!(!step_section(&mut o, &visible, shown[0], -1));
        assert!(!step_section(&mut o, &visible, *shown.last().unwrap(), 1));
        // Down by one.
        assert!(step_section(&mut o, &visible, ItemSection::Info, 1));
        let shown: Vec<_> = o.iter().copied().filter(|s| visible.contains(s)).collect();
        assert_eq!(shown[0], ItemSection::Notes);
        assert_eq!(shown[1], ItemSection::Info);
    }

    #[test]
    fn old_preference_files_without_a_section_order_still_load() {
        use crate::types::PersistedPrefs;
        let mut v = serde_json::to_value(PersistedPrefs::default()).unwrap();
        v.as_object_mut().unwrap().remove("item_section_order");
        let prefs: PersistedPrefs = serde_json::from_value(v).expect("old prefs load");
        assert!(prefs.item_section_order.is_empty());
        assert_eq!(merge_section_order(&prefs.item_section_order), ItemSection::DEFAULT_ORDER.to_vec());

        // A saved order survives the round trip through the preferences file.
        let mut order = ItemSection::DEFAULT_ORDER.to_vec();
        move_section_before(&mut order, ItemSection::Tags, Some(ItemSection::Info));
        let saved = PersistedPrefs { item_section_order: section_order_to_ids(&order), ..Default::default() };
        let back: PersistedPrefs =
            serde_json::from_str(&serde_json::to_string(&saved).unwrap()).unwrap();
        assert_eq!(merge_section_order(&back.item_section_order), order);
    }

    #[test]
    fn pane_ids_round_trip() {
        for s in ItemSection::DEFAULT_ORDER {
            assert_eq!(ItemSection::parse(s.pane_id()), Some(s));
            assert_eq!(ItemSection::parse(s.id()), Some(s));
        }
        assert_eq!(ItemSection::parse("inspector"), None);
    }
}
