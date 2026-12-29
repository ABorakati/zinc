//! Desktop optional resizable AI Chat sidebar host slot for `ZincApp`.
//!
//! Keeps `zn-gpui-app` decoupled from `zn-chat-ui` until the shared workspace
//! manifests (`gpui-rs/Cargo.toml`, `gpui-rs/crates/zn-gpui-app/Cargo.toml`) are
//! updated by the app owner to depend on `zn-chat-ui`.
//!
//! No fake backend or mock conversations exist here:
//! - When `mounted_view` is `Some(view)`, the sidebar hosts the real
//!   `zn_chat_ui::ChatSidebarView` entity (mounted via
//!   `ZincApp::mount_chat_sidebar_view`).
//! - When `mounted_view` is `None`, opening the sidebar displays an honest
//!   unattached state with the external CLI trust notice and read-only
//!   selection context summary.

use gpui::{AnyElement, AnyView, FontWeight, IntoElement, div, prelude::*, px};
use zn_ui_theme::{ThemeTokens, icon, with_alpha};

pub const CHAT_SIDEBAR_DEFAULT_W: f32 = 360.0;
pub const CHAT_SIDEBAR_MIN_W: f32 = 280.0;
pub const CHAT_SIDEBAR_MAX_W: f32 = 640.0;

/// Plain-language privacy and permissions notice matching `zn_chat_ui::default_external_cli_trust_notice`.
pub const EXTERNAL_CLI_TRUST_NOTICE: &str = "This assistant runs outside Zinc with your own permissions and sends the text of the papers \
     you choose to its provider. Zinc does not read or store your sign-in details. Replies and \
     links are treated as untrusted, and library changes always need your approval.";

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
    /// Renders either the mounted `zn_chat_ui::ChatSidebarView` or an honest
    /// unattached shell explaining that the ACP controller is not wired yet.
    pub fn render_panel(
        &self,
        context: &HostChatContext,
        theme: &ThemeTokens,
        close_btn: AnyElement,
    ) -> AnyElement {
        if let Some(view) = self.mounted_view.clone() {
            return div()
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
                .into_any_element();
        }

        let context_summary = match (context.selected_items.len(), &context.active_reader) {
            (0, None) => "No item selected".to_owned(),
            (n, None) => format!("{n} selected item{}", if n == 1 { "" } else { "s" }),
            (0, Some(r)) => format!("Reader open: {}", r.title),
            (n, Some(r)) => format!("{n} selected · Reader: {}", r.title),
        };

        div()
            .id("zinc-chat-sidebar-shell")
            .flex()
            .flex_col()
            .flex_none()
            .h_full()
            .min_h_0()
            .w(px(clamp_chat_sidebar_width(self.width)))
            .bg(theme.card)
            .border_l_1()
            .border_color(theme.border)
            .child(
                div()
                    .flex()
                    .flex_none()
                    .items_center()
                    .justify_between()
                    .gap(px(6.))
                    .px(px(12.))
                    .py(px(8.))
                    .border_b_1()
                    .border_color(theme.border_soft)
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(6.))
                            .child(icon("message-square-sparkle", 14., theme.muted_foreground))
                            .child(
                                div()
                                    .text_size(px(12.5 * theme.scale))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(theme.foreground)
                                    .child("AI Chat"),
                            ),
                    )
                    .child(close_btn),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(10.))
                    .p(px(12.))
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap(px(4.))
                            .rounded(px(theme.radius_md))
                            .border_1()
                            .border_color(with_alpha(theme.warning_foreground, 0.35))
                            .bg(with_alpha(theme.warning_foreground, 0.08))
                            .p(px(10.))
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap(px(6.))
                                    .child(icon("alert-triangle", 13., theme.warning_foreground))
                                    .child(
                                        div()
                                            .text_size(px(12. * theme.scale))
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_color(theme.warning_foreground)
                                            .child("Privacy and permissions notice"),
                                    ),
                            )
                            .child(
                                div()
                                    .text_size(px(11.5 * theme.scale))
                                    .text_color(theme.foreground)
                                    .child(EXTERNAL_CLI_TRUST_NOTICE),
                            ),
                    )
                    .child(
                        div()
                            .text_size(px(11.5 * theme.scale))
                            .text_color(theme.muted_foreground)
                            .child(context_summary),
                    )
                    .child(
                        div()
                            .text_size(px(11.5 * theme.scale))
                            .text_color(theme.muted_foreground)
                            .child(
                                "AI Chat is turned off. Turn it on in Settings > Integrations to choose an assistant you already have installed.",
                            ),
                    ),
            )
            .into_any_element()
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
