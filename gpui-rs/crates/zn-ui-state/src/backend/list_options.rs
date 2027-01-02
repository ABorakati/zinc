//! The options of the List and the Classic view, as the panel behind "Customise" shows them.

use zn_base::schema::canonical_field;

use super::{AppState, is_plugin_column_id, saved_search_full, tag_columns::tag_of_column};
use crate::types::{CardOption, MenuAction, PluginColumnDef};

/// Fields that the panel offers under "More fields", with the names of the item schema.
pub const MORE_FIELDS: &[&str] = &[
    "date", "journalAbbreviation", "volume", "issue", "pages", "number", "edition", "series", "section", "place",
    "shortTitle", "ISBN", "ISSN", "PMID", "PMCID", "url", "accessDate", "libraryCatalog", "callNumber", "archive",
    "archiveLocation", "rights",
];

/// Columns of the Classic view that a card does not have a place for.
pub const MORE_CARD_FIELDS: &[&str] = &["publisher", "language", "dateAdded", "dateModified", "extra"];

/// The field of the item schema with this name.
pub fn schema_field(id: &str) -> Option<&'static str> {
    canonical_field(id)
}

/// The name of a field in the language of the person.
pub fn field_name(id: &str) -> String {
    saved_search_full::field_label(id)
}

impl AppState {
    /// The columns that plugins add and that can be chosen.
    pub fn plugin_fields(&self) -> impl Iterator<Item = &PluginColumnDef> {
        self.plugins.columns.iter().filter(|column| column.in_picker)
    }

    /// The extra fields of a card that exist now. Those of a plugin that is off wait for it.
    pub fn shown_card_fields(&self) -> impl Iterator<Item = &str> {
        let exists = |id: &&str| {
            if tag_of_column(id).is_some() {
                return self.tag_column(id).is_some();
            }
            !is_plugin_column_id(id) || self.plugins.columns.iter().any(|column| column.id == *id)
        };
        self.card_fields.iter().map(String::as_str).filter(exists)
    }

    /// The fields that the list has to read for the columns and the cards, besides those it always reads.
    pub(super) fn chosen_fields(&self) -> impl Iterator<Item = &'static str> {
        let fields = self.visible_columns.iter().chain(&self.card_fields).filter_map(|id| canonical_field(id));
        fields.chain(self.show_card_citekey.then_some("citationKey"))
    }

    pub(super) fn toggle_card_field(&mut self, id: String) {
        match self.card_fields.iter().position(|field| *field == id) {
            Some(at) => drop(self.card_fields.remove(at)),
            None => self.card_fields.push(id),
        }
    }

    /// What one can sort by besides the usual fields: every other field that a column or a card shows.
    pub fn more_sort_keys(&self, usual: &[&str]) -> Vec<String> {
        let mut keys: Vec<String> = Vec::new();
        for id in self.visible_columns.iter().chain(&self.card_fields) {
            let key = if is_plugin_column_id(id) {
                self.plugins.columns.iter().find(|column| column.id == *id && column.sortable).map(|_| id.as_str())
            } else if tag_of_column(id).is_some() {
                self.tag_column(id).map(|_| id.as_str())
            } else {
                canonical_field(id).filter(|id| *id != "title" && *id != "publicationTitle")
            };
            if let Some(key) = key
                && !usual.contains(&key)
                && !keys.iter().any(|known| known == key)
            {
                keys.push(key.to_owned());
            }
        }
        keys
    }

    /// Whether the option that `action` changes is on now.
    pub fn is_option_on(&self, action: &MenuAction) -> bool {
        match action {
            MenuAction::ToggleColumn(id) => self.visible_columns.contains(id),
            MenuAction::ToggleListCheckboxes => self.show_list_checkboxes,
            MenuAction::SetChildOrder(order) => self.child_order == *order,
            MenuAction::SetCardDensity(density) => self.card_density == *density,
            MenuAction::SetCardPreview(mode) => self.card_tile_mode == *mode,
            MenuAction::ToggleCardField(id) => self.card_fields.contains(id),
            MenuAction::ToggleCardOption(option) => self.is_card_option_on(*option),
            _ => false,
        }
    }

    fn is_card_option_on(&self, option: CardOption) -> bool {
        match option {
            CardOption::SiteIcons => self.card_fetch_site_icons,
            CardOption::Star => self.show_card_star,
            CardOption::Tags => self.show_card_tags,
            CardOption::Venue => self.show_card_venue,
            CardOption::Abstract => self.show_card_abstract,
            CardOption::Doi => self.show_card_doi,
            CardOption::Citekey => self.show_card_citekey,
            CardOption::Icons => self.show_card_icons,
            CardOption::Unread => self.show_unread_dots,
            CardOption::OpenButton => self.show_card_actions && self.show_card_action_primary,
            CardOption::WebpageButton => self.show_card_actions && self.show_card_action_webpage,
            CardOption::CiteButton => self.show_card_actions && self.show_card_action_cite,
            CardOption::QuickCopyButton => self.show_card_actions && self.show_card_action_quick_copy,
        }
    }

    pub(super) fn toggle_card_option(&mut self, option: CardOption) {
        if option.is_button() && !self.show_card_actions {
            // Settings can hide all buttons at once. Then the one that is chosen here is the first.
            self.show_card_actions = true;
            self.show_card_action_primary = false;
            self.show_card_action_webpage = false;
            self.show_card_action_cite = false;
            self.show_card_action_quick_copy = false;
        }
        let value = match option {
            CardOption::SiteIcons => &mut self.card_fetch_site_icons,
            CardOption::Star => &mut self.show_card_star,
            CardOption::Tags => &mut self.show_card_tags,
            CardOption::Venue => &mut self.show_card_venue,
            CardOption::Abstract => &mut self.show_card_abstract,
            CardOption::Doi => &mut self.show_card_doi,
            CardOption::Citekey => &mut self.show_card_citekey,
            CardOption::Icons => &mut self.show_card_icons,
            CardOption::Unread => &mut self.show_unread_dots,
            CardOption::OpenButton => &mut self.show_card_action_primary,
            CardOption::WebpageButton => &mut self.show_card_action_webpage,
            CardOption::CiteButton => &mut self.show_card_action_cite,
            CardOption::QuickCopyButton => &mut self.show_card_action_quick_copy,
        };
        *value = !*value;
    }
}
