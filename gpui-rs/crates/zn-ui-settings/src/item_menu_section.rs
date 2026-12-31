//! Settings > General > Item menu: which actions the item right-click menu shows at the top level
//! and which sit inside its "More" submenu. Each action has a switch (on: top level, off: More) and
//! up and down buttons that move it within its side; "Restore default" puts the menu back.

use gpui::{
    Context, Entity, FontWeight, IntoElement, ParentElement, Render,
    StatefulInteractiveElement, Styled, Subscription, Window, div, px,
};
use zn_ui_state::{AppState, ItemMenuEntry};
use zn_ui_theme::{ButtonVariant, ThemeTokens, button, toggle_switch};

/// The two lists of menu entries and the button that restores the default menu.
pub(crate) struct ItemMenuSettingsView {
    state: Entity<AppState>,
    _watch: Subscription,
}

impl ItemMenuSettingsView {
    pub(crate) fn new(state: Entity<AppState>, cx: &mut Context<Self>) -> Self {
        let watch = cx.observe(&state, |_, _, cx| cx.notify());
        Self {
            state,
            _watch: watch,
        }
    }

    /// One row: the switch, the name, and the up and down buttons.
    fn row(
        &self,
        entry: ItemMenuEntry,
        on: bool,
        first: bool,
        last: bool,
        theme: &ThemeTokens,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let id = entry as usize;
        let state = self.state.clone();
        let switch = toggle_switch(("settings-item-menu-on", id), on, theme).on_click(
            move |_ev, _window, cx| {
                state.update(cx, |st, cx| st.set_item_menu_entry_shown(entry, !on, cx));
            },
        );
        let mut up = button(
            ("settings-item-menu-up", id),
            zn_ui_theme::tr(zn_i18n::MsgId::SettingsBtnUp),
            Some("chevron-up"),
            ButtonVariant::Ghost,
            26.,
            theme,
        );
        if first {
            up = up.opacity(0.4);
        } else {
            up = up.on_click(cx.listener(move |this, _ev, _window, cx| {
                this.state
                    .update(cx, |st, cx| st.move_item_menu_entry(entry, -1, cx));
            }));
        }
        let mut down = button(
            ("settings-item-menu-down", id),
            zn_ui_theme::tr(zn_i18n::MsgId::SettingsBtnDown),
            Some("chevron-down"),
            ButtonVariant::Ghost,
            26.,
            theme,
        );
        if last {
            down = down.opacity(0.4);
        } else {
            down = down.on_click(cx.listener(move |this, _ev, _window, cx| {
                this.state
                    .update(cx, |st, cx| st.move_item_menu_entry(entry, 1, cx));
            }));
        }
        div()
            .flex()
            .flex_row()
            .items_center()
            .gap(px(12.))
            .py(px(4.))
            .w_full()
            .child(switch)
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .text_size(px(13. * theme.scale))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(theme.foreground)
                    .truncate()
                    .child(entry.display_label()),
            )
            .child(up)
            .child(down)
    }

    fn heading(
        text: impl Into<gpui::SharedString>,
        note: impl Into<gpui::SharedString>,
        theme: &ThemeTokens,
    ) -> impl IntoElement {
        div()
            .flex()
            .flex_col()
            .gap(px(2.))
            .pt(px(6.))
            .child(
                div()
                    .text_size(px(12. * theme.scale))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(theme.foreground)
                    .child(text.into()),
            )
            .child(
                div()
                    .text_size(px(11.5 * theme.scale))
                    .text_color(theme.muted_foreground)
                    .child(note.into()),
            )
    }
}

impl Render for ItemMenuSettingsView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.global::<ThemeTokens>().clone();
        let state = self.state.read(cx);
        let chat = state.ai_chat.enabled;
        let layout = state.item_menu.clone();
        let listed = |e: &ItemMenuEntry| chat || *e != ItemMenuEntry::AddToAiChat;
        let mut top = layout.top_level();
        top.retain(listed);
        let mut more = layout.in_more();
        more.retain(listed);

        let mut top_list = div().flex().flex_col().w_full().max_w(px(560.));
        let top_count = top.len();
        if top.is_empty() {
            top_list = top_list.child(
                div()
                    .text_size(px(12. * theme.scale))
                    .text_color(theme.muted_foreground)
                    .child(zn_ui_theme::tr(zn_i18n::MsgId::SettingsItemMenuEmptyTop)),
            );
        }
        for (i, entry) in top.into_iter().enumerate() {
            top_list =
                top_list.child(self.row(entry, true, i == 0, i + 1 == top_count, &theme, cx));
        }

        let mut more_list = div().flex().flex_col().w_full().max_w(px(560.));
        let more_count = more.len();
        if more.is_empty() {
            more_list = more_list.child(
                div()
                    .text_size(px(12. * theme.scale))
                    .text_color(theme.muted_foreground)
                    .child(zn_ui_theme::tr(zn_i18n::MsgId::SettingsItemMenuEmptyMore)),
            );
        }
        for (i, entry) in more.into_iter().enumerate() {
            more_list =
                more_list.child(self.row(entry, false, i == 0, i + 1 == more_count, &theme, cx));
        }

        let is_default = layout.is_default();
        let mut restore = button(
            "settings-item-menu-restore",
            zn_ui_theme::tr(zn_i18n::MsgId::SettingsRestoreDefault),
            None,
            ButtonVariant::Outline,
            28.,
            &theme,
        );
        if is_default {
            restore = restore.opacity(0.5);
        } else {
            restore = restore.on_click(cx.listener(|this, _ev, _window, cx| {
                this.state
                    .update(cx, |st, cx| st.restore_default_item_menu(cx));
            }));
        }

        div()
            .flex()
            .flex_col()
            .gap(px(8.))
            .w_full()
            .child(Self::heading(
                zn_ui_theme::tr(zn_i18n::MsgId::SettingsItemMenuInMenu),
                zn_ui_theme::tr(zn_i18n::MsgId::SettingsItemMenuInMenuDesc),
                &theme,
            ))
            .child(top_list)
            .child(Self::heading(
                zn_ui_theme::tr(zn_i18n::MsgId::SettingsItemMenuInMore),
                zn_ui_theme::tr(zn_i18n::MsgId::SettingsItemMenuInMoreDesc),
                &theme,
            ))
            .child(more_list)
            .child(div().flex().flex_row().gap(px(8.)).child(restore))
    }
}
