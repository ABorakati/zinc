//! What the Info, Collections, Tags and Related sections do when the user acts on them: change
//! the item type, put the item in or take it out of a collection, pick a tag suggestion, search
//! the library for an item to relate, open a DOI or web address.

use gpui::{App, Context, Focusable, Window};
use serde_json::{Map, Value};
use zn_db::db::items::get_item_detail;
use zn_db::db::tags::TagCount;
use zn_ui_state::backend::item_fields::{
    CreatorSuggestion, FieldValueSuggestion, METADATA_SUGGESTION_LIMIT, TAG_SUGGESTION_LIMIT,
    is_autosuggest_field,
};
use zn_ui_state::{RelatedItem, ToastKind};

use crate::ItemPaneView;
use crate::schema_fields::{
    COLLECTION_CHOICE_LIMIT, CollectionChoice, TypeChangePlan, collection_choices,
    plan_item_type_change,
};
use crate::util::{data_str, open_external_url_in_app};

/// Items listed in the "Add Related" picker while the user types.
pub(crate) const RELATED_RESULT_LIMIT: usize = 8;

/// An item type change that loses text and waits for the user to confirm.
#[derive(Debug, Clone)]
pub(crate) struct PendingTypeChange {
    pub(crate) item_key: String,
    pub(crate) plan: TypeChangePlan,
}

impl ItemPaneView {
    /// The data of an item: the open item's, or read from the library.
    fn item_data(&self, item_key: &str, cx: &App) -> Option<Map<String, Value>> {
        let s = self.state.read(cx);
        if let Some(det) = s.selected_detail.as_ref() {
            if data_str(det, "key") == item_key {
                return Some(det.data.clone());
            }
        }
        get_item_detail(s.db(), item_key)
            .ok()
            .flatten()
            .map(|d| d.data)
    }

    // -- item type ------------------------------------------------------------------------

    /// Open or close the list of item types under the Item Type row.
    pub(crate) fn toggle_type_picker(&mut self, cx: &mut Context<Self>) {
        self.type_picker_open = !self.type_picker_open;
        if self.type_picker_open {
            self.type_picker_scroll
                .set_offset(gpui::point(gpui::px(0.), gpui::px(0.)));
        }
        cx.notify();
    }

    /// The user chose item type `to` for the item. A type that keeps every filled-in field is
    /// applied at once. One that loses fields waits for the user's confirmation.
    pub(crate) fn request_item_type_change(
        &mut self,
        item_key: &str,
        to: &str,
        cx: &mut Context<Self>,
    ) {
        self.type_picker_open = false;
        self.pending_type_change = None;
        let Some(data) = self.item_data(item_key, cx) else {
            cx.notify();
            return;
        };
        if data.get("itemType").and_then(Value::as_str) == Some(to) {
            cx.notify();
            return;
        }
        match plan_item_type_change(&data, to) {
            Ok(plan) if plan.lost.is_empty() => self.apply_item_type_change(item_key, to, cx),
            Ok(plan) => {
                self.pending_type_change = Some(PendingTypeChange {
                    item_key: item_key.to_owned(),
                    plan,
                });
                cx.notify();
            }
            Err(e) => {
                self.state.update(cx, |s, cx| {
                    s.toast(
                        zn_ui_theme::tr(zn_i18n::MsgId::ItemPaneErrChangeType),
                        Some(e),
                        ToastKind::Error,
                        cx,
                    );
                });
                cx.notify();
            }
        }
    }

    /// The user confirmed the pending item type change.
    pub(crate) fn confirm_item_type_change(&mut self, cx: &mut Context<Self>) {
        match self.pending_type_change.take() {
            Some(p) => self.apply_item_type_change(&p.item_key, &p.plan.to, cx),
            None => cx.notify(),
        }
    }

    /// The user kept the item's type.
    pub(crate) fn cancel_item_type_change(&mut self, cx: &mut Context<Self>) {
        self.pending_type_change = None;
        cx.notify();
    }

    fn apply_item_type_change(&mut self, item_key: &str, to: &str, cx: &mut Context<Self>) {
        // Text typed into a field and not yet saved goes into the item before it is converted.
        self.close_field_edit(cx);
        let to = to.to_owned();
        self.state.update(cx, |s, cx| {
            s.patch_item_field(item_key, "itemType", Value::String(to), cx);
        });
        cx.notify();
    }

    // -- collections ----------------------------------------------------------------------

    /// Open or close the "Add to collection" picker.
    pub(crate) fn toggle_collection_picker(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.adding_collection = !self.adding_collection;
        if self.adding_collection {
            self.collection_search_input
                .update(cx, |inp, cx| inp.set_text("", cx));
            let fh = self.collection_search_input.read(cx).focus_handle(cx);
            window.focus(&fh, cx);
        }
        cx.notify();
    }

    /// The collections the open item can still be added to, for what is typed in the picker.
    pub(crate) fn collection_choices_now(&self, cx: &App) -> Vec<CollectionChoice> {
        let s = self.state.read(cx);
        let mine = s
            .selected_detail
            .as_ref()
            .map(|d| d.collections.clone())
            .unwrap_or_default();
        collection_choices(
            &s.collections,
            &mine,
            self.collection_search_input.read(cx).text(),
            COLLECTION_CHOICE_LIMIT,
        )
    }

    /// Add the item to a collection and close the picker.
    pub(crate) fn add_collection_choice(
        &mut self,
        item_key: &str,
        collection_key: &str,
        cx: &mut Context<Self>,
    ) {
        self.adding_collection = false;
        self.collection_search_input
            .update(cx, |inp, cx| inp.set_text("", cx));
        self.state.update(cx, |s, cx| {
            s.add_item_to_collection(item_key, collection_key, cx);
        });
        cx.notify();
    }

    /// Enter in the picker's box: add the item to the first collection listed.
    pub(crate) fn add_first_collection_choice(&mut self, cx: &mut Context<Self>) {
        let Some(item_key) = self.state.read(cx).primary_selected.clone() else {
            return;
        };
        let first = self.collection_choices_now(cx).into_iter().next();
        if let Some(choice) = first {
            self.add_collection_choice(&item_key, &choice.key, cx);
        }
    }

    /// Take the item out of one collection.
    pub(crate) fn remove_from_collection(
        &mut self,
        item_key: &str,
        collection_key: &str,
        cx: &mut Context<Self>,
    ) {
        self.state.update(cx, |s, cx| {
            s.remove_item_from_collection(item_key, collection_key, cx);
        });
        cx.notify();
    }

    // -- tags -----------------------------------------------------------------------------

    /// Tags of the library that match what is typed in the tag box, leaving out the ones the open
    /// item already has.
    pub(crate) fn tag_suggestions(&self, cx: &App) -> Vec<TagCount> {
        let query = self.tag_input.read(cx).text();
        if query.trim().is_empty() {
            return Vec::new();
        }
        let s = self.state.read(cx);
        let have: Vec<String> = s
            .selected_detail
            .as_ref()
            .map(|d| d.tags.iter().map(|t| t.tag.clone()).collect())
            .unwrap_or_default();
        s.suggest_tags(query, &have, TAG_SUGGESTION_LIMIT)
    }

    /// Give the open item a tag and empty the tag box.
    pub(crate) fn add_tag_to_open_item(&mut self, tag: &str, cx: &mut Context<Self>) {
        let tag = tag.trim().to_owned();
        self.tag_suggest_index = None;
        if !tag.is_empty() {
            if let Some(key) = self.state.read(cx).primary_selected.clone() {
                self.state.update(cx, |s, cx| {
                    s.add_tag_to_item(&key, &tag, cx);
                });
            }
        }
        self.tag_input.update(cx, |inp, cx| inp.set_text("", cx));
        cx.notify();
    }

    /// Down / Up in the tag box: move the highlight through the suggestions.
    pub(crate) fn move_tag_suggestion(&mut self, down: bool, cx: &mut Context<Self>) {
        let n = self.tag_suggestions(cx).len();
        self.tag_suggest_index = if n == 0 {
            None
        } else {
            Some(match (self.tag_suggest_index, down) {
                (None, true) => 0,
                (None, false) => n - 1,
                (Some(i), true) => (i + 1) % n,
                (Some(i), false) => (i + n - 1) % n,
            })
        };
        cx.notify();
    }

    /// Tab in the tag box: take the highlighted suggestion, or the first one. Returns whether
    /// there was a suggestion to take.
    pub(crate) fn accept_tag_suggestion(&mut self, cx: &mut Context<Self>) -> bool {
        let suggestions = self.tag_suggestions(cx);
        let pick = self
            .tag_suggest_index
            .and_then(|i| suggestions.get(i))
            .or_else(|| suggestions.first())
            .map(|t| t.tag.clone());
        match pick {
            Some(tag) => {
                self.add_tag_to_open_item(&tag, cx);
                true
            }
            None => false,
        }
    }

    // -- metadata field & creator auto-suggest --------------------------------------------

    /// Library values matching what is typed in an auto-suggested metadata field (such as
    /// publication title, publisher, or place).
    pub(crate) fn field_suggestions(&self, field: &str, cx: &App) -> Vec<FieldValueSuggestion> {
        if !is_autosuggest_field(field) {
            return Vec::new();
        }
        let query = self.field_input.read(cx).text();
        self.state
            .read(cx)
            .suggest_field_values(field, query, METADATA_SUGGESTION_LIMIT)
    }

    /// Down / Up in an auto-suggested metadata field: move the highlight through suggestions.
    pub(crate) fn move_field_suggestion(
        &mut self,
        field: &str,
        down: bool,
        cx: &mut Context<Self>,
    ) {
        let n = self.field_suggestions(field, cx).len();
        self.field_suggest_index = if n == 0 {
            None
        } else {
            Some(match (self.field_suggest_index, down) {
                (None, true) => 0,
                (None, false) => n - 1,
                (Some(i), true) => (i + 1) % n,
                (Some(i), false) => (i + n - 1) % n,
            })
        };
        cx.notify();
    }

    /// Apply a chosen metadata field suggestion into `field_input`.
    pub(crate) fn apply_field_suggestion(&mut self, value: &str, cx: &mut Context<Self>) {
        self.field_suggest_index = None;
        let next = value.to_owned();
        self.field_input.update(cx, |inp, cx| inp.replace_text(next, cx));
        cx.notify();
    }

    /// Tab in an auto-suggested metadata field: apply the highlighted suggestion, or the first
    /// one if it differs from what is already typed. Returns whether a suggestion was applied.
    pub(crate) fn accept_field_suggestion(&mut self, field: &str, cx: &mut Context<Self>) -> bool {
        let suggestions = self.field_suggestions(field, cx);
        let pick = self
            .field_suggest_index
            .and_then(|i| suggestions.get(i))
            .or_else(|| suggestions.first())
            .map(|s| s.value.clone());
        let Some(value) = pick else {
            return false;
        };
        if self.field_suggest_index.is_none()
            && value.trim() == self.field_input.read(cx).text().trim()
        {
            return false;
        }
        self.apply_field_suggestion(&value, cx);
        true
    }

    /// Creators in the open library matching what is typed in the last-name (`field_input`) and
    /// first-name (`creator_first_input`) boxes.
    pub(crate) fn creator_suggestions(&self, cx: &App) -> Vec<CreatorSuggestion> {
        let last = self.field_input.read(cx).text();
        let first = if self.creator_two_field {
            self.creator_first_input.read(cx).text()
        } else {
            ""
        };
        self.state
            .read(cx)
            .suggest_creators(last, first, METADATA_SUGGESTION_LIMIT)
    }

    /// Down / Up in a creator editor row: move the highlight through creator suggestions.
    pub(crate) fn move_creator_suggestion(&mut self, down: bool, cx: &mut Context<Self>) {
        let n = self.creator_suggestions(cx).len();
        self.creator_suggest_index = if n == 0 {
            None
        } else {
            Some(match (self.creator_suggest_index, down) {
                (None, true) => 0,
                (None, false) => n - 1,
                (Some(i), true) => (i + 1) % n,
                (Some(i), false) => (i + n - 1) % n,
            })
        };
        cx.notify();
    }

    /// Apply a chosen creator suggestion into both last-name (`field_input`) and first-name
    /// (`creator_first_input`) boxes.
    pub(crate) fn apply_creator_suggestion(
        &mut self,
        last_name: &str,
        first_name: &str,
        cx: &mut Context<Self>,
    ) {
        let two_field = self.creator_two_field || !first_name.trim().is_empty();
        self.creator_suggest_index = None;
        self.set_creator_inputs(
            two_field,
            last_name.to_owned(),
            first_name.to_owned(),
            cx,
        );
        cx.notify();
    }

    /// Tab in a creator editor row: apply the highlighted suggestion, or the first one if it
    /// differs from what is already in the boxes. Returns whether a suggestion was applied.
    pub(crate) fn accept_creator_suggestion(&mut self, cx: &mut Context<Self>) -> bool {
        let suggestions = self.creator_suggestions(cx);
        let pick = self
            .creator_suggest_index
            .and_then(|i| suggestions.get(i))
            .or_else(|| suggestions.first())
            .cloned();
        let Some(c) = pick else {
            return false;
        };
        if self.creator_suggest_index.is_none()
            && c.last_name.trim() == self.field_input.read(cx).text().trim()
            && c.first_name.trim() == self.creator_first_input.read(cx).text().trim()
        {
            return false;
        }
        self.apply_creator_suggestion(&c.last_name, &c.first_name, cx);
        true
    }

    // -- related items --------------------------------------------------------------------

    /// Search the whole library (not only the list on screen) for items to relate to. The open
    /// item and the items already related to it are left out.
    pub(crate) fn search_related_candidates(&mut self, query: &str, cx: &mut Context<Self>) {
        let s = self.state.read(cx);
        let (open_key, related): (String, Vec<String>) = match s.selected_detail.as_ref() {
            Some(d) => (
                data_str(d, "key").to_owned(),
                d.related
                    .iter()
                    .flatten()
                    .map(|r| r.key.clone())
                    .collect(),
            ),
            None => (String::new(), Vec::new()),
        };
        // Ask for extra rows so leaving some out still fills the list.
        let mut found = s.search_library_items(query, RELATED_RESULT_LIMIT + related.len() + 1);
        found.retain(|r| r.key != open_key && !related.contains(&r.key));
        found.truncate(RELATED_RESULT_LIMIT);
        self.related_results = found;
        cx.notify();
    }

    /// The library search result the picker lists.
    pub(crate) fn related_results_now(&self) -> &[RelatedItem] {
        &self.related_results
    }

    // -- links ----------------------------------------------------------------------------

    /// Open a DOI page or web address from an Info row.
    pub(crate) fn open_field_link(&mut self, url: &str, cx: &mut Context<Self>) {
        if let Err(e) = open_external_url_in_app(url, cx) {
            self.state.update(cx, |s, cx| {
                s.toast(
                    zn_ui_theme::tr(zn_i18n::MsgId::StateCouldNotOpenLink),
                    Some(e),
                    ToastKind::Error,
                    cx,
                );
            });
        }
    }
}
