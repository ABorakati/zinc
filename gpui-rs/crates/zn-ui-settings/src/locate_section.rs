//! Settings > General > Locate: the search engines of an item's Locate menu. Each engine can be
//! turned on or off, moved up or down and removed. A new engine comes from the address of an
//! OpenSearch description (an XML file a search site publishes) or from Zotero's own list, which is
//! only read, never changed (`gpui-ui/src/locate/settings.tsx`).

use gpui::{
    div, px, AppContext, Context, Entity, FontWeight, IntoElement, ParentElement, Render, SharedString,
    StatefulInteractiveElement, Styled, Subscription, Window,
};
use zn_ui_state::AppState;
use zn_ui_theme::{
    button, toggle_switch, ButtonVariant, TextInputEvent, ThemeTokens, ZnTextInput,
};

/// The engine list and the controls under it. It keeps its own text box for a new address.
pub(crate) struct LocateSettingsView {
    state: Entity<AppState>,
    url_input: Entity<ZnTextInput>,
    _subs: Vec<Subscription>,
}

impl LocateSettingsView {
    pub(crate) fn new(state: Entity<AppState>, cx: &mut Context<Self>) -> Self {
        let url_input = cx.new(|cx| {
            ZnTextInput::new("https://example.org/opensearch.xml", cx)
                .with_bordered()
                .with_font_size(12.5)
        });
        let watch_state = cx.observe(&state, |_, _, cx| cx.notify());
        let watch_input = cx.subscribe(&url_input, |this, _input, event: &TextInputEvent, cx| zn_ui_theme::hot_call(|| {
            if matches!(event, TextInputEvent::Submit(_)) {
                this.add_from_address(cx);
            }
        }));
        Self {
            state,
            url_input,
            _subs: vec![watch_state, watch_input],
        }
    }

    fn add_from_address(&mut self, cx: &mut Context<Self>) {
        let address = self.url_input.read(cx).text().to_owned();
        if address.trim().is_empty() {
            return;
        }
        self.state
            .update(cx, |st, cx| st.locate_add_from_url(&address, cx));
        self.url_input
            .update(cx, |input, cx| input.set_text("", cx));
    }
}

/// The site of an engine's address, for the line under its name.
fn site_of(template: &str) -> String {
    let rest = template
        .split_once("://")
        .map_or(template, |(_, rest)| rest);
    rest.split(['/', '?', '#', '{'])
        .next()
        .unwrap_or(rest)
        .to_owned()
}

impl Render for LocateSettingsView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.global::<ThemeTokens>().clone();
        let (engines, adding) = {
            let st = self.state.read(cx);
            (st.extra.locate_engines.clone(), st.extra.locate_adding)
        };
        let count = engines.len();

        let mut list = div().flex().flex_col().w_full().max_w(px(560.));
        if engines.is_empty() {
            list = list.child(
                div()
                    .text_size(px(12. * theme.scale))
                    .text_color(theme.muted_foreground)
                    .child(zn_ui_theme::tr(zn_i18n::MsgId::SettingsLocateNoEngines)),
            );
        }
        for (i, engine) in engines.iter().enumerate() {
            let state = self.state.clone();
            let enabled = engine.enabled;
            let post = engine.method == zn_ui_state::locate::LocateMethod::Post;
            let note = if post {
                format!(
                    "{}{}",
                    site_of(&engine.url_template),
                    zn_ui_theme::tr(zn_i18n::MsgId::SettingsLocatePostUnsupported)
                )
            } else {
                site_of(&engine.url_template)
            };
            let switch = toggle_switch(("settings-locate-enabled", i), enabled, &theme).on_click(
                move |_ev, _window, cx| {
                    state.update(cx, |st, cx| st.locate_set_enabled(i, !enabled, cx));
                },
            );
            let mut up = button(
                ("settings-locate-up", i),
                zn_ui_theme::tr(zn_i18n::MsgId::SettingsBtnUp),
                Some("chevron-up"),
                ButtonVariant::Ghost,
                26.,
                &theme,
            );
            if i == 0 {
                up = up.opacity(0.4);
            } else {
                up = up.on_click(cx.listener(move |this, _ev, _window, cx| {
                    this.state.update(cx, |st, cx| st.locate_move(i, -1, cx));
                }));
            }
            let mut down = button(
                ("settings-locate-down", i),
                zn_ui_theme::tr(zn_i18n::MsgId::SettingsBtnDown),
                Some("chevron-down"),
                ButtonVariant::Ghost,
                26.,
                &theme,
            );
            if i + 1 == count {
                down = down.opacity(0.4);
            } else {
                down = down.on_click(cx.listener(move |this, _ev, _window, cx| {
                    this.state.update(cx, |st, cx| st.locate_move(i, 1, cx));
                }));
            }
            let remove = button(
                ("settings-locate-remove", i),
                zn_ui_theme::tr(zn_i18n::MsgId::CommonRemove),
                Some("trash-2"),
                ButtonVariant::Ghost,
                26.,
                &theme,
            )
            .on_click(cx.listener(move |this, _ev, _window, cx| {
                this.state.update(cx, |st, cx| st.locate_remove(i, cx));
            }));
            list = list.child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(12.))
                    .py(px(6.))
                    .w_full()
                    .child(switch)
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .flex_1()
                            .min_w_0()
                            .opacity(if enabled { 1.0 } else { 0.55 })
                            .child(
                                div()
                                    .text_size(px(13. * theme.scale))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(theme.foreground)
                                    .truncate()
                                    .child(SharedString::from(engine.name.clone())),
                            )
                            .child(
                                div()
                                    .text_size(px(11. * theme.scale))
                                    .text_color(theme.muted_foreground)
                                    .truncate()
                                    .child(SharedString::from(note)),
                            ),
                    )
                    .child(up)
                    .child(down)
                    .child(remove),
            );
        }

        let address = self.url_input.clone();
        let add_button = button(
            "settings-locate-add",
            if adding {
                zn_ui_theme::tr(zn_i18n::MsgId::ChromeAddingEllipsis)
            } else {
                zn_ui_theme::tr(zn_i18n::MsgId::SettingsLocateAddEngine)
            },
            None,
            ButtonVariant::Outline,
            28.,
            &theme,
        )
        .on_click(cx.listener(move |this, _ev, _window, cx| {
            this.add_from_address(cx);
        }));
        let add_row = div()
            .flex()
            .flex_row()
            .items_center()
            .gap(px(8.))
            .w_full()
            .max_w(px(560.))
            .child(div().flex_1().min_w_0().child(address))
            .child(add_button);

        let import = button(
            "settings-locate-import",
            zn_ui_theme::tr(zn_i18n::MsgId::SettingsLocateImportZotero),
            None,
            ButtonVariant::Outline,
            28.,
            &theme,
        )
        .on_click(cx.listener(|this, _ev, _window, cx| {
            this.state
                .update(cx, |st, cx| st.locate_import_from_zotero(None, cx));
        }));
        let restore = button(
            "settings-locate-restore",
            zn_ui_theme::tr(zn_i18n::MsgId::SettingsRestoreDefaults),
            None,
            ButtonVariant::Outline,
            28.,
            &theme,
        )
        .on_click(cx.listener(|this, _ev, _window, cx| {
            this.state
                .update(cx, |st, cx| st.locate_restore_defaults(cx));
        }));

        div()
            .flex()
            .flex_col()
            .gap(px(10.))
            .w_full()
            .child(list)
            .child(
                div()
                    .text_size(px(12. * theme.scale))
                    .text_color(theme.muted_foreground)
                    .child(zn_ui_theme::tr(zn_i18n::MsgId::SettingsLocateOpenSearchHint)),
            )
            .child(add_row)
            .child(
                div()
                    .flex()
                    .flex_row()
                    .flex_wrap()
                    .gap(px(8.))
                    .child(import)
                    .child(restore),
            )
            .child(
                div()
                    .text_size(px(11.5 * theme.scale))
                    .text_color(theme.muted_foreground)
                    .child(zn_ui_theme::tr(zn_i18n::MsgId::SettingsLocateZoteroHint)),
            )
    }
}
