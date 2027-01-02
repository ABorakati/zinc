//! Open-reader page suggestion state and inline label-row chip, shared by the
//! Word/LibreOffice citation window, Zinc's Citation Manager window, and the
//! Citation Manager sidebar.

use std::collections::HashSet;

use gpui::{
    AnyElement, App, ClickEvent, FontWeight, InteractiveElement, IntoElement, KeyDownEvent,
    ParentElement, Role, SharedString, StatefulInteractiveElement, Styled, Window, div, px,
};
use zn_ui_state::ReaderPageSuggestion;
use zn_ui_theme::{LogicalStyled, ThemeTokens, WhenExt, icon};

use super::cite_menus::cite_tooltip;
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

/// Compact visible text inside the inline suggestion chip: bare printed page label (e.g. `"322"`)
/// when the PDF defines `/PageLabels`, or `"PDF p. 2"` when falling back to the file page number.
pub(crate) fn suggestion_chip_label(suggestion: &ReaderPageSuggestion) -> SharedString {
    if suggestion.is_printed_label {
        SharedString::from(suggestion.label.clone())
    } else {
        zn_ui_theme::tf(
            zn_i18n::MsgId::IntOpenFilePageChip,
            &[("page", zn_i18n::Arg::Text(&suggestion.label))],
        )
    }
}

/// Full localized sentence used as the chip's tooltip and screen-reader `aria_label`.
pub(crate) fn suggestion_full_label(suggestion: &ReaderPageSuggestion) -> SharedString {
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

/// Height of the single-line label row shared by the Page / Locator field (with or without its
/// inline suggestion chip) and its sibling Prefix / Suffix columns so no extra height is added.
pub(crate) fn locator_label_row_height(theme: &ThemeTokens) -> f32 {
    (18. * theme.scale).round()
}

/// Render the Page / Locator label row with an optional compact clickable suggestion chip at its
/// trailing end. Long field labels ellipsize while the chip stays intact.
pub(crate) fn render_locator_label_row(
    label: SharedString,
    label_font_size: f32,
    chip_id: &'static str,
    suggestion: Option<&ReaderPageSuggestion>,
    highlighted: bool,
    theme: &ThemeTokens,
    on_accept: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> AnyElement {
    let row_h = locator_label_row_height(theme);
    let mut row = div()
        .flex()
        .flex_row_dir(theme.dir)
        .items_center()
        .justify_between()
        .gap(px(4.))
        .w_full()
        .min_w_0()
        .h(px(row_h))
        .child(
            div()
                .flex_1()
                .min_w_0()
                .overflow_hidden()
                .whitespace_nowrap()
                .text_ellipsis()
                .text_size(px(label_font_size * theme.scale))
                .font_weight(FontWeight::MEDIUM)
                .text_color(theme.muted_foreground)
                .child(label),
        );

    if let Some(sug) = suggestion {
        let chip_text = suggestion_chip_label(sug);
        let full_text = suggestion_full_label(sug);
        let fg = if highlighted {
            theme.primary_foreground
        } else {
            theme.primary_deep
        };
        let bg = if highlighted {
            theme.primary
        } else {
            theme.primary_soft
        };
        let hover_bg = if highlighted {
            theme.primary
        } else {
            theme.primary_tint
        };
        row = row.child(
            div()
                .id(chip_id)
                .debug_selector(move || chip_id.to_owned())
                .role(Role::Button)
                .aria_label(full_text.clone())
                .aria_keyshortcuts("ArrowDown Enter")
                .when(highlighted, |d| d.aria_active_descendant())
                .tooltip(cite_tooltip(full_text))
                .flex_none()
                .flex()
                .flex_row_dir(theme.dir)
                .items_center()
                .gap(px(3.))
                .h(px(row_h))
                .px(px(5.))
                .rounded(px(theme.radius_sm))
                .border_1()
                .border_color(if highlighted {
                    theme.primary
                } else {
                    theme.primary_line
                })
                .bg(bg)
                .cursor_pointer()
                .hover(move |s| s.bg(hover_bg))
                .on_click(on_accept)
                .child(icon("book-open", (10. * theme.scale).min(14.), fg))
                .child(
                    div()
                        .flex_none()
                        .whitespace_nowrap()
                        .text_size(px(10. * theme.scale))
                        .line_height(px(11. * theme.scale))
                        .font_weight(if highlighted {
                            FontWeight::SEMIBOLD
                        } else {
                            FontWeight::MEDIUM
                        })
                        .text_color(fg)
                        .child(chip_text),
                ),
        );
    }

    row.into_any_element()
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
    fn chip_and_full_labels_distinguish_printed_label_from_pdf_file_page() {
        let printed = ReaderPageSuggestion::printed("322");
        let file_page = ReaderPageSuggestion::file_page("2");
        assert_eq!(suggestion_chip_label(&printed).as_ref(), "322");
        assert_eq!(suggestion_chip_label(&file_page).as_ref(), "PDF p. 2");

        let printed_full = suggestion_full_label(&printed);
        let file_full = suggestion_full_label(&file_page);
        assert!(printed_full.contains("322"), "printed tooltip: {printed_full}");
        assert!(file_full.contains("2"), "file page tooltip: {file_full}");
        assert_ne!(
            printed_full.replace("322", "{p}"),
            file_full.replace("2", "{p}"),
            "printed page labels and PDF file page numbers must be named differently"
        );
    }
}
