//! Open-reader page suggestion state and accessible popup row, shared by the
//! Word/LibreOffice citation window, Zinc's Citation Manager window, and the
//! Citation Manager sidebar.

use std::collections::HashSet;

use gpui::{
    AnyElement, App, ClickEvent, FontWeight, InteractiveElement, IntoElement, KeyDownEvent,
    ParentElement, Role, SharedString, StatefulInteractiveElement, Styled, Window, div, px,
};
use zn_ui_state::ReaderPageSuggestion;
use zn_ui_theme::{LogicalStyled, ThemeTokens, WhenExt, icon, with_alpha};

use super::integration_dialog::ClusterItem;

/// Tracks dismissed items and keyboard highlight state for the open-reader page suggestion.
#[derive(Debug, Default)]
pub(crate) struct PageSuggestionState {
    dismissed: HashSet<String>,
    highlighted: bool,
}

impl PageSuggestionState {
    pub(crate) fn clear(&mut self) {
        self.dismissed.clear();
        self.highlighted = false;
    }

    pub(crate) fn clear_highlight(&mut self) {
        self.highlighted = false;
    }

    pub(crate) fn is_highlighted(&self) -> bool {
        self.highlighted
    }

    /// Re-enable suggestions for `item_key` when a paper is freshly added to a cluster.
    pub(crate) fn undismiss_key(&mut self, item_key: &str) {
        let key = item_key.trim();
        if !key.is_empty() {
            self.dismissed.remove(key);
        }
        self.highlighted = false;
    }

    /// Dismiss the suggestion for `item` (via Escape or typing in the page field).
    pub(crate) fn dismiss_item(&mut self, item: &ClusterItem) -> bool {
        self.highlighted = false;
        let Some(key) = item.key.as_deref().map(str::trim).filter(|k| !k.is_empty()) else {
            return false;
        };
        self.dismissed.insert(key.to_owned())
    }

    /// Return the suggestion to show for `item`, or `None` when:
    /// - `item` already has a non-empty locator (never suggest over an existing page),
    /// - the user dismissed the suggestion for this item, or
    /// - no non-empty open-reader page suggestion is available.
    pub(crate) fn visible_for(
        &self,
        item: &ClusterItem,
        live: Option<ReaderPageSuggestion>,
    ) -> Option<ReaderPageSuggestion> {
        if !item.locator.trim().is_empty() {
            return None;
        }
        let key = item.key.as_deref().map(str::trim).filter(|k| !k.is_empty())?;
        if self.dismissed.contains(key) {
            return None;
        }
        let sug = live?;
        let trimmed = sug.label.trim();
        if trimmed.is_empty() {
            return None;
        }
        Some(ReaderPageSuggestion {
            label: trimmed.to_owned(),
            is_printed_label: sug.is_printed_label,
        })
    }

    /// Apply `suggestion` to `item` after explicit acceptance (click or Down then Enter).
    pub(crate) fn accept(
        &mut self,
        item: &mut ClusterItem,
        suggestion: &ReaderPageSuggestion,
    ) -> String {
        let value = suggestion.label.trim().to_owned();
        item.locator = value.clone();
        if item.label.trim().is_empty() {
            item.label = "page".to_owned();
        }
        self.highlighted = false;
        value
    }

    /// Handle plain `Down` / `Up` keys from the Page / Locator field while a suggestion is
    /// visible. Returns `true` when the key was handled and should not propagate.
    pub(crate) fn handle_arrow_key(&mut self, ev: &KeyDownEvent, has_visible: bool) -> bool {
        if !has_visible {
            self.highlighted = false;
            return false;
        }
        let mods = ev.keystroke.modifiers;
        if mods.control || mods.platform || mods.alt || mods.shift {
            return false;
        }
        match ev.keystroke.key.as_str() {
            "down" => {
                self.highlighted = true;
                true
            }
            "up" if self.highlighted => {
                self.highlighted = false;
                true
            }
            _ => false,
        }
    }
}

/// Format the localized visible and accessible label for a suggestion, clearly distinguishing
/// a PDF's printed `/PageLabels` entry from the 1-based file page number fallback.
pub(crate) fn suggestion_display_label(suggestion: &ReaderPageSuggestion) -> SharedString {
    if suggestion.is_printed_label {
        zn_ui_theme::tf(
            zn_i18n::MsgId::IntUseOpenPage,
            &[("page", zn_i18n::Arg::Text(&suggestion.label))],
        )
    } else {
        zn_ui_theme::tf(
            zn_i18n::MsgId::IntUseOpenFilePage,
            &[("page", zn_i18n::Arg::Text(&suggestion.label))],
        )
    }
}

/// Render the accessible single-option suggestion popup below the Page / Locator field.
pub(crate) fn render_page_suggestion_popup(
    list_id: &'static str,
    option_id: &'static str,
    suggestion: &ReaderPageSuggestion,
    highlighted: bool,
    theme: &ThemeTokens,
    on_accept: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> AnyElement {
    let label = suggestion_display_label(suggestion);
    let hover_bg = with_alpha(theme.primary, 0.14);
    let selected_bg = theme.primary_soft;

    div()
        .id(list_id)
        .role(Role::ListBox)
        .aria_label(zn_ui_theme::tr(zn_i18n::MsgId::IntA11yPageSuggestion))
        .w_full()
        .p(px(2.))
        .rounded(px(theme.radius_md))
        .border_1()
        .border_color(if highlighted {
            theme.primary
        } else {
            theme.primary_line
        })
        .bg(theme.popover)
        .shadow(theme.card_shadow())
        .child(
            div()
                .id(option_id)
                .debug_selector(move || option_id.to_owned())
                .role(Role::ListBoxOption)
                .aria_label(label.clone())
                .aria_selected(highlighted)
                .when(highlighted, |d| d.aria_active_descendant())
                .aria_keyshortcuts("ArrowDown Enter")
                .flex()
                .flex_row_dir(theme.dir)
                .items_center()
                .gap(px(6.))
                .w_full()
                .min_h(px(crate::grow(theme.scale, 26.)))
                .px(px(8.))
                .py(px(3.))
                .rounded(px(theme.radius_sm))
                .bg(if highlighted {
                    selected_bg
                } else {
                    theme.popover
                })
                .cursor_pointer()
                .hover(move |s| s.bg(hover_bg))
                .on_click(on_accept)
                .child(icon("book-open", 12., theme.primary_deep))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .overflow_hidden()
                        .whitespace_nowrap()
                        .text_ellipsis()
                        .text_size(px(11.5 * theme.scale))
                        .font_weight(if highlighted {
                            FontWeight::SEMIBOLD
                        } else {
                            FontWeight::MEDIUM
                        })
                        .text_color(theme.primary_deep)
                        .child(label),
                ),
        )
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use gpui::{Keystroke, Modifiers};

    use super::*;

    fn key_ev(key: &str, modifiers: Modifiers) -> KeyDownEvent {
        KeyDownEvent {
            keystroke: Keystroke {
                modifiers,
                key: key.to_owned(),
                key_char: None,
            },
            is_held: false,
            prefer_character_input: false,
        }
    }

    #[test]
    fn arrow_navigation_highlights_and_unhighlights_only_without_modifiers() {
        let mut state = PageSuggestionState::default();
        assert!(!state.is_highlighted());

        // No visible suggestion -> Down is ignored.
        assert!(!state.handle_arrow_key(&key_ev("down", Modifiers::default()), false));
        assert!(!state.is_highlighted());

        // Modified Down is ignored.
        let ctrl = Modifiers {
            control: true,
            ..Modifiers::default()
        };
        assert!(!state.handle_arrow_key(&key_ev("down", ctrl), true));
        assert!(!state.is_highlighted());

        // Plain Down highlights; a second Down keeps consuming propagation so it never leaks.
        assert!(state.handle_arrow_key(&key_ev("down", Modifiers::default()), true));
        assert!(state.is_highlighted());
        assert!(state.handle_arrow_key(&key_ev("down", Modifiers::default()), true));
        assert!(state.is_highlighted());

        // Plain Up clears highlight.
        assert!(state.handle_arrow_key(&key_ev("up", Modifiers::default()), true));
        assert!(!state.is_highlighted());
    }

    #[test]
    fn display_label_distinguishes_printed_label_from_pdf_file_page() {
        let printed = suggestion_display_label(&ReaderPageSuggestion::printed("iv"));
        let file_page = suggestion_display_label(&ReaderPageSuggestion::file_page("6"));
        assert!(printed.contains("iv"), "printed label: {printed}");
        assert!(file_page.contains("6"), "file page label: {file_page}");
        assert_ne!(
            printed.replace("iv", "{p}"),
            file_page.replace("6", "{p}"),
            "printed page labels and PDF file page numbers must be named differently"
        );
    }
}
