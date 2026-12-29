//! Desktop optional resizable AI Chat sidebar host slot for `ZincApp`.
//!
//! It holds the `zn_chat_ui::ChatSidebarView` and its width. The sidebar opens only while AI Chat
//! is turned on.
//!
//! The view keeps the keyboard in the pane (`ChatSidebarView::pane_focus`): once the user clicked
//! or tabbed into it, every key is the chat's, except the app-wide ones (see
//! `ZincApp::on_key_down` and `app_key_bindings`).

use gpui::{AnyElement, AnyView, IntoElement, div, prelude::*, px};
use zn_ui_theme::ThemeTokens;

pub const CHAT_SIDEBAR_DEFAULT_W: f32 = 360.0;
pub const CHAT_SIDEBAR_MIN_W: f32 = 280.0;
pub const CHAT_SIDEBAR_MAX_W: f32 = 640.0;

/// Clamps sidebar width (logical px) to safe desktop bounds, falling back to default on NaN/Inf.
pub fn clamp_chat_sidebar_width(width: f32) -> f32 {
    if !width.is_finite() {
        return CHAT_SIDEBAR_DEFAULT_W;
    }
    width.clamp(CHAT_SIDEBAR_MIN_W, CHAT_SIDEBAR_MAX_W)
}

/// Strict 8-character uppercase ASCII alphanumeric Zinc/Zotero item key validator.
pub fn is_valid_zinc_item_key(key: &str) -> bool {
    key.len() == 8
        && key
            .bytes()
            .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit())
}

/// Parses an optional strict citation locator (`p=<1..=6 digits>`, 1-based) into
/// a 0-based page index for `ReaderView::go_to_page`.
///
/// Returns `Ok(None)` when `locator` is `None`, `Ok(Some(idx))` when strictly
/// valid, and `Err(())` for any malformed or unsafe locator string.
pub fn parse_page_locator(locator: Option<&str>) -> Result<Option<usize>, ()> {
    let Some(raw) = locator else {
        return Ok(None);
    };
    let page_str = raw.strip_prefix("p=").ok_or(())?;
    if page_str.is_empty() || page_str.len() > 6 || !page_str.bytes().all(|b| b.is_ascii_digit()) {
        return Err(());
    }
    let page_1based: usize = page_str.parse().map_err(|_| ())?;
    if page_1based == 0 {
        return Err(());
    }
    Ok(Some(page_1based - 1))
}

/// Read-only metadata snapshot for one selected library item.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HostSelectionItem {
    pub item_key: String,
    pub title: String,
    pub creators_summary: Option<String>,
    pub year: Option<i64>,
}

/// Read-only metadata snapshot for the currently active reader tab.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HostReaderContext {
    pub item_key: String,
    pub tab_id: String,
    pub title: String,
}

/// Read-only host context snapshot ready to push into `zn_chat_ui::ChatSidebarView`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct HostChatContext {
    pub selected_items: Vec<HostSelectionItem>,
    pub active_reader: Option<HostReaderContext>,
}

/// Host state for the optional desktop AI Chat sidebar owned by `ZincApp`.
pub struct ChatSidebarHost {
    pub open: bool,
    pub width: f32,
    pub mounted_view: Option<AnyView>,
}

impl Default for ChatSidebarHost {
    fn default() -> Self {
        Self {
            open: false,
            width: CHAT_SIDEBAR_DEFAULT_W,
            mounted_view: None,
        }
    }
}

impl ChatSidebarHost {
    /// The mounted `zn_chat_ui::ChatSidebarView`.
    pub fn render_panel(&self, theme: &ThemeTokens) -> Option<AnyElement> {
        let view = self.mounted_view.clone()?;
        Some(
            div()
                .id("zinc-chat-sidebar-mounted")
                .flex()
                .flex_col()
                .flex_none()
                .h_full()
                .min_h_0()
                .w(px(clamp_chat_sidebar_width(self.width)))
                .bg(theme.card)
                .border_l_1()
                .border_color(theme.border)
                .child(view)
                .into_any_element(),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn width_clamp_and_citation_validators_fail_closed() {
        assert_eq!(clamp_chat_sidebar_width(120.0), CHAT_SIDEBAR_MIN_W);
        assert_eq!(clamp_chat_sidebar_width(420.0), 420.0);
        assert_eq!(clamp_chat_sidebar_width(999.0), CHAT_SIDEBAR_MAX_W);
        assert_eq!(clamp_chat_sidebar_width(f32::NAN), CHAT_SIDEBAR_DEFAULT_W);

        assert!(is_valid_zinc_item_key("ABCD1234"));
        assert!(!is_valid_zinc_item_key("abcd1234"));
        assert!(!is_valid_zinc_item_key("https://x"));
        assert!(!is_valid_zinc_item_key("SHORT"));

        assert_eq!(parse_page_locator(None), Ok(None));
        assert_eq!(parse_page_locator(Some("p=1")), Ok(Some(0)));
        assert_eq!(parse_page_locator(Some("p=12")), Ok(Some(11)));
        assert_eq!(parse_page_locator(Some("p=0")), Err(()));
        assert_eq!(parse_page_locator(Some("p=../1")), Err(()));
        assert_eq!(parse_page_locator(Some("javascript:1")), Err(()));
    }
}
