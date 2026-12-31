//! Settings > AI > Tools from plugins: who may use the tools that a plugin brings for assistants.

use gpui::{
    Div, Entity, FontWeight, InteractiveElement, IntoElement, ParentElement, SharedString,
    StatefulInteractiveElement, Styled, div, px,
};
use zn_ui_state::{AppState, InstalledPluginInfo, PluginToolInfo, ToolAgreement, ToolAudience};
use zn_ui_theme::{
    ButtonVariant, LogicalStyled, ThemeTokens, WhenExt, button, toggle_switch, tr, tr_args,
};
use zn_i18n::MsgId;

use crate::controls::setting_row_block;
use crate::sections::{SettingMeta, localized_setting_description, localized_setting_label};

/// The names of `tools`, or nothing.
fn names<'a>(tools: impl Iterator<Item = &'a PluginToolInfo>) -> Option<String> {
    let names: Vec<&str> = tools.map(|tool| tool.name.as_str()).collect();
    (!names.is_empty()).then(|| names.join(", "))
}

pub(crate) fn render_row(
    plugins: &[InstalledPluginInfo],
    ai_chat: bool,
    other_ai_apps: bool,
    state: &Entity<AppState>,
    meta: &'static SettingMeta,
    last: bool,
    theme: &ThemeTokens,
) -> Div {
    let note = |text: SharedString| {
        div()
            .text_start(theme.dir)
            .text_size(px(12. * theme.scale))
            .text_color(theme.muted_foreground)
            .child(text)
    };
    let mut list = div().flex().flex_col().gap(px(8.)).w_full();
    let mut none = true;
    // A plugin that is off or offers nothing now keeps its switches while one of them is on.
    for plugin in plugins
        .iter()
        .filter(|p| !p.tools.is_empty() || p.tools_in_chat || p.tools_for_apps)
    {
        none = false;
        let listed = |id: MsgId, tools: &str| tr_args(id, &[("tools", tools)]);
        let tools = match names(plugin.tools.iter()) {
            None => tr(MsgId::SettingsPluginToolsNoneNow),
            Some(tools) => listed(MsgId::SettingsPluginToolsList, &tools),
        };
        // Other AI apps get only what the user agreed to: an update may bring more.
        let not_agreed: Vec<SharedString> = [
            (ToolAgreement::New, MsgId::SettingsPluginToolsNew),
            (ToolAgreement::Changed, MsgId::SettingsPluginToolsChanged),
        ]
        .into_iter()
        .filter(|_| plugin.tools_for_apps)
        .filter_map(|(agreement, id)| {
            let tools = plugin.tools.iter().filter(|tool| tool.for_apps == agreement);
            Some(listed(id, &names(tools)?))
        })
        .collect();
        let switch = |to: ToolAudience, on: bool, label: MsgId, text: MsgId, off: Option<MsgId>| {
            let label = tr(label);
            let (state, id) = (state.clone(), plugin.id.clone());
            let kind = if to == ToolAudience::Chat { "chat" } else { "apps" };
            let selector = format!("settings-plugin-tools-{kind}-{}", plugin.id);
            let aria = tr_args(
                MsgId::SettingsPluginToolsSwitchAria,
                &[("label", label.as_str()), ("plugin", plugin.name.as_str())],
            );
            let toggle = toggle_switch(SharedString::from(selector.clone()), on, theme)
                .debug_selector(move || selector)
                .aria_label(aria)
                .on_click(move |_ev, _window, cx| {
                    state.update(cx, |s, cx| s.set_plugin_tools_offered(&id, to, !on, cx));
                });
            div()
                .flex()
                .flex_row_dir(theme.dir)
                .items_center()
                .justify_between()
                .gap(px(12.))
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .min_w_0()
                        .flex_1()
                        .child(
                            div()
                                .text_size(px(12.5 * theme.scale))
                                .text_color(theme.foreground)
                                .text_start(theme.dir)
                                .child(label),
                        )
                        .child(note(match off {
                            Some(off) => format!("{} {}", tr(text), tr(off)).into(),
                            None => tr(text),
                        })),
                )
                .child(toggle)
        };
        list = list.child(
            div()
                .flex()
                .flex_col()
                .gap(px(8.))
                .rounded(px(theme.radius_md))
                .border_1()
                .border_color(theme.border_soft)
                .bg(theme.background)
                .px(px(12.))
                .py(px(10.))
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .child(
                            div()
                                .text_size(px(13. * theme.scale))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(theme.foreground)
                                .text_start(theme.dir)
                                .child(plugin.name.clone()),
                        )
                        .child(note(tools))
                        .when(!plugin.enabled, |el| {
                            el.child(note(tr(MsgId::SettingsPluginToolsPluginOff)))
                        }),
                )
                .child(switch(
                    ToolAudience::Chat,
                    plugin.tools_in_chat,
                    MsgId::SettingsPluginToolsChat,
                    MsgId::SettingsPluginToolsChatDesc,
                    (!ai_chat).then_some(MsgId::SettingsPluginToolsChatOff),
                ))
                .child(switch(
                    ToolAudience::OtherApps,
                    plugin.tools_for_apps,
                    MsgId::SettingsPluginToolsApps,
                    MsgId::SettingsPluginToolsAppsDesc,
                    (!other_ai_apps).then_some(MsgId::SettingsPluginToolsAppsOff),
                ))
                .when(!not_agreed.is_empty(), |el| {
                    let label = tr(MsgId::SettingsPluginToolsOfferToo);
                    let aria = tr_args(
                        MsgId::SettingsPluginToolsSwitchAria,
                        &[("label", label.as_str()), ("plugin", plugin.name.as_str())],
                    );
                    let selector = format!("settings-plugin-tools-more-{}", plugin.id);
                    let (state, id) = (state.clone(), plugin.id.clone());
                    let offer = button(
                        SharedString::from(selector.clone()),
                        label,
                        None,
                        ButtonVariant::Outline,
                        28.,
                        theme,
                    )
                    .debug_selector(move || selector)
                    .aria_label(aria)
                    .on_click(move |_ev, _window, cx| {
                        state.update(cx, |s, cx| {
                            s.set_plugin_tools_offered(&id, ToolAudience::OtherApps, true, cx);
                        });
                    });
                    el.child(
                        div()
                            .flex()
                            .flex_row_dir(theme.dir)
                            .items_center()
                            .justify_between()
                            .gap(px(12.))
                            .child(
                                div()
                                    .flex()
                                    .flex_col()
                                    .min_w_0()
                                    .flex_1()
                                    .children(not_agreed.into_iter().map(note)),
                            )
                            .child(offer),
                    )
                }),
        );
    }
    if none {
        list = list.child(note(tr(if cfg!(target_arch = "wasm32") {
            MsgId::SettingsStatusDesktopOnly
        } else {
            MsgId::SettingsPluginToolsEmpty
        })));
    }
    let description = localized_setting_description(meta);
    setting_row_block(
        &localized_setting_label(meta),
        description.as_deref(),
        last,
        list.into_any_element(),
        theme,
    )
}
