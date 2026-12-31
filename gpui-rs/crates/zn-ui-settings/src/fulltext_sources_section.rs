use gpui::{
    AppContext, AsyncApp, Context, Div, Entity, FontWeight, InteractiveElement, IntoElement,
    ParentElement, StatefulInteractiveElement, Styled, Subscription, WeakEntity, div, px,
};
use zn_http_fetch::fulltext_sources::{
    FullTextSettings, FullTextSource, InstitutionSearchHit, InstitutionSettings,
    search_institutions,
};
use zn_ui_state::AppState;
use zn_ui_theme::{
    ButtonVariant, TextInputEvent, ThemeTokens, ZnTextInput, button, divider, icon, spinner,
    toggle_switch, with_alpha,
};

use crate::controls::{BadgeTone, setting_row, setting_row_block, status_badge};
use crate::sections::{SectionId, SettingMeta};
use crate::view::SettingsView;

const MAX_VISIBLE_HITS: usize = 8;

#[derive(Clone, Copy)]
enum Field {
    Email,
    SemanticScholarKey,
    CoreKey,
}

impl Field {
    fn value(self, settings: &mut FullTextSettings) -> &mut String {
        match self {
            Self::Email => &mut settings.unpaywall_email,
            Self::SemanticScholarKey => &mut settings.semantic_scholar_key,
            Self::CoreKey => &mut settings.core_key,
        }
    }

    fn save(self, state: &mut AppState, text: &str, cx: &mut Context<AppState>) {
        let value = self.value(&mut state.fulltext_settings);
        if value.as_str() != text.trim() {
            *value = text.trim().to_owned();
            state.save_prefs_now();
            cx.notify();
        }
    }
}

#[derive(Clone, Copy)]
enum InstitutionField {
    OpenAthensDomain,
    ShibbolethEntityId,
    ProxyPrefix,
}

impl InstitutionField {
    fn save(self, state: &mut AppState, text: &str, cx: &mut Context<AppState>) {
        let trimmed = text.trim();
        let value = (!trimmed.is_empty()).then(|| trimmed.to_owned());

        let mut next = state
            .fulltext_settings
            .institution
            .clone()
            .unwrap_or_else(|| InstitutionSettings {
                name: zn_ui_theme::tr(zn_i18n::MsgId::SettingsFulltextCustomLibrarySetup).to_string(),
                ..InstitutionSettings::default()
            });

        let slot = match self {
            Self::OpenAthensDomain => &mut next.openathens_domain,
            Self::ShibbolethEntityId => &mut next.shibboleth_entity_id,
            Self::ProxyPrefix => &mut next.proxy_prefix,
        };
        if *slot == value {
            return;
        }
        *slot = value;
        if next.name.trim().is_empty() {
            next.name =
                zn_ui_theme::tr(zn_i18n::MsgId::SettingsFulltextCustomLibrarySetup).to_string();
        }

        let all_empty = next
            .openathens_domain
            .as_deref()
            .is_none_or(|s| s.trim().is_empty())
            && next
                .shibboleth_entity_id
                .as_deref()
                .is_none_or(|s| s.trim().is_empty())
            && next
                .proxy_prefix
                .as_deref()
                .is_none_or(|s| s.trim().is_empty());

        let final_inst = if all_empty && next.id.is_none() {
            None
        } else {
            Some(next)
        };
        state.set_fulltext_institution(final_inst, cx);
    }
}

fn method_badge_label(method: &str) -> &str {
    match method {
        "openathens" => "OpenAthens",
        "saml" => "Shibboleth",
        "ezproxy" => "EZproxy",
        other => other,
    }
}

fn start_federation_search(
    view: &mut SettingsView,
    query: String,
    cx: &mut Context<SettingsView>,
) {
    let trimmed = query.trim().to_owned();
    if trimmed.is_empty() {
        return;
    }
    view.fulltext.search_generation = view.fulltext.search_generation.wrapping_add(1);
    let generation = view.fulltext.search_generation;
    view.fulltext.searching_federation = true;
    cx.notify();

    let query_for_bg = trimmed.clone();
    let bg = cx
        .background_executor()
        .spawn(async move { search_institutions(&query_for_bg, true) });
    cx.spawn(async move |this: WeakEntity<SettingsView>, cx: &mut AsyncApp| {
        let hits = bg.await;
        let _ = this.update(cx, |view, cx| {
            if view.fulltext.search_generation != generation {
                return;
            }
            view.fulltext.searching_federation = false;
            view.fulltext.last_online_query = Some(trimmed);
            view.fulltext.search_hits = hits;
            cx.notify();
        });
    })
    .detach();
}

fn apply_institution_hit(
    view: &mut SettingsView,
    hit: InstitutionSearchHit,
    cx: &mut Context<SettingsView>,
) {
    let settings = hit.into_settings();
    let openathens = settings.openathens_domain.clone().unwrap_or_default();
    let shibboleth = settings.shibboleth_entity_id.clone().unwrap_or_default();
    let proxy_prefix = settings.proxy_prefix.clone().unwrap_or_default();

    view.fulltext.state.update(cx, |s, cx| {
        s.set_fulltext_institution(Some(settings), cx);
        cx.notify();
    });
    view.fulltext
        .openathens_input
        .update(cx, |inp, cx| inp.set_text(openathens, cx));
    view.fulltext
        .shibboleth_input
        .update(cx, |inp, cx| inp.set_text(shibboleth, cx));
    view.fulltext
        .proxy_prefix_input
        .update(cx, |inp, cx| inp.set_text(proxy_prefix, cx));
    view.fulltext
        .institution_query
        .update(cx, |inp, cx| inp.set_text("", cx));
    view.fulltext.search_generation = view.fulltext.search_generation.wrapping_add(1);
    view.fulltext.searching_federation = false;
    view.fulltext.last_online_query = None;
    view.fulltext.search_hits.clear();
    cx.notify();
}

fn clear_institution(view: &mut SettingsView, cx: &mut Context<SettingsView>) {
    view.fulltext.state.update(cx, |s, cx| {
        s.set_fulltext_institution(None, cx);
    });
    view.fulltext
        .openathens_input
        .update(cx, |inp, cx| inp.set_text("", cx));
    view.fulltext
        .shibboleth_input
        .update(cx, |inp, cx| inp.set_text("", cx));
    view.fulltext
        .proxy_prefix_input
        .update(cx, |inp, cx| inp.set_text("", cx));
    cx.notify();
}

pub(crate) struct FullTextSection {
    state: Entity<AppState>,
    inputs: [Entity<ZnTextInput>; 3],
    institution_query: Entity<ZnTextInput>,
    openathens_input: Entity<ZnTextInput>,
    shibboleth_input: Entity<ZnTextInput>,
    proxy_prefix_input: Entity<ZnTextInput>,
    search_hits: Vec<InstitutionSearchHit>,
    searching_federation: bool,
    search_generation: u64,
    last_online_query: Option<String>,
    _subscriptions: Vec<Subscription>,
}

impl FullTextSection {
    pub(crate) fn new(state: Entity<AppState>, cx: &mut Context<SettingsView>) -> Self {
        let mut settings = state.read(cx).fulltext_settings.clone();
        let mut subscriptions = Vec::new();
        let paste_key_ph = zn_ui_theme::tr(zn_i18n::MsgId::SettingsFulltextPasteApiKey);
        let inputs = [
            (Field::Email, gpui::SharedString::new_static("you@example.org")),
            (Field::SemanticScholarKey, paste_key_ph.clone()),
            (Field::CoreKey, paste_key_ph),
        ]
        .map(|(field, placeholder)| {
            let value = field.value(&mut settings).clone();
            let input = cx.new(|cx| {
                ZnTextInput::new(placeholder, cx)
                    .with_value(value)
                    .with_bordered()
            });
            let state = state.clone();
            subscriptions.push(cx.subscribe(
                &input,
                move |_, _, event: &TextInputEvent, cx| {
                    zn_ui_theme::hot_call(|| match event {
                        TextInputEvent::Submit(text) => {
                            state.update(cx, |s, cx| field.save(s, text, cx))
                        }
                        _ => cx.notify(),
                    })
                },
            ));
            input
        });

        let institution_query = cx.new(|cx| {
            ZnTextInput::new(zn_ui_theme::tr(zn_i18n::MsgId::SettingsSearchUniversitiesPh),
                cx,
            )
            .with_bordered()
        });
        let query_handle = institution_query.clone();
        subscriptions.push(cx.subscribe(
            &institution_query,
            move |view, _, event: &TextInputEvent, cx| {
                zn_ui_theme::hot_call(|| match event {
                    TextInputEvent::Changed(text) => {
                        view.fulltext.search_generation =
                            view.fulltext.search_generation.wrapping_add(1);
                        view.fulltext.searching_federation = false;
                        view.fulltext.last_online_query = None;
                        let trimmed = text.trim();
                        if trimmed.is_empty() {
                            view.fulltext.search_hits.clear();
                        } else {
                            view.fulltext.search_hits = search_institutions(trimmed, false);
                        }
                        cx.notify();
                    }
                    TextInputEvent::Submit(text) => {
                        start_federation_search(view, text.clone(), cx);
                    }
                    TextInputEvent::Cancel => {
                        query_handle.update(cx, |inp, cx| inp.set_text("", cx));
                        view.fulltext.search_generation =
                            view.fulltext.search_generation.wrapping_add(1);
                        view.fulltext.searching_federation = false;
                        view.fulltext.last_online_query = None;
                        view.fulltext.search_hits.clear();
                        cx.notify();
                    }
                })
            },
        ));

        let initial_inst = settings.institution.as_ref();
        let make_inst_input = |field: InstitutionField,
                               placeholder: gpui::SharedString,
                               initial: String,
                               subscriptions: &mut Vec<Subscription>,
                               cx: &mut Context<SettingsView>| {
            let input = cx.new(|cx| {
                ZnTextInput::new(placeholder, cx)
                    .with_value(initial)
                    .with_bordered()
            });
            let state = state.clone();
            subscriptions.push(cx.subscribe(
                &input,
                move |_, _, event: &TextInputEvent, cx| {
                    zn_ui_theme::hot_call(|| match event {
                        TextInputEvent::Submit(text) => {
                            state.update(cx, |s, cx| field.save(s, text, cx))
                        }
                        _ => cx.notify(),
                    })
                },
            ));
            input
        };

        let openathens_input = make_inst_input(
            InstitutionField::OpenAthensDomain,
            zn_ui_theme::tr(zn_i18n::MsgId::SettingsFulltextDomainPlaceholder),
            initial_inst
                .and_then(|i| i.openathens_domain.clone())
                .unwrap_or_default(),
            &mut subscriptions,
            cx,
        );
        let shibboleth_input = make_inst_input(
            InstitutionField::ShibbolethEntityId,
            gpui::SharedString::new_static("e.g. https://idp.example.edu/idp/shibboleth"),
            initial_inst
                .and_then(|i| i.shibboleth_entity_id.clone())
                .unwrap_or_default(),
            &mut subscriptions,
            cx,
        );
        let proxy_prefix_input = make_inst_input(
            InstitutionField::ProxyPrefix,
            gpui::SharedString::new_static("e.g. https://login.ezproxy.example.edu/login?url="),
            initial_inst
                .and_then(|i| i.proxy_prefix.clone())
                .unwrap_or_default(),
            &mut subscriptions,
            cx,
        );

        Self {
            state,
            inputs,
            institution_query,
            openathens_input,
            shibboleth_input,
            proxy_prefix_input,
            search_hits: Vec::new(),
            searching_federation: false,
            search_generation: 0,
            last_online_query: None,
            _subscriptions: subscriptions,
        }
    }

    pub(crate) fn render_row(
        &self,
        meta: &'static SettingMeta,
        last: bool,
        theme: &ThemeTokens,
        cx: &mut Context<SettingsView>,
    ) -> Div {
        let control = match meta.id {
            "fulltext.institution" => self.render_institution(theme, cx),
            "fulltext.openathens_domain" => self.render_institution_field(
                meta.id,
                &self.openathens_input,
                InstitutionField::OpenAthensDomain,
                theme,
            ),
            "fulltext.shibboleth_entity_id" => self.render_institution_field(
                meta.id,
                &self.shibboleth_input,
                InstitutionField::ShibbolethEntityId,
                theme,
            ),
            "fulltext.proxy_prefix" => self.render_proxy_prefix_field(meta.id, theme, cx),
            "fulltext.sources" => self.render_sources(theme, cx),
            id => {
                let (index, field) = match id {
                    "fulltext.email" => (0, Field::Email),
                    "fulltext.semantic_scholar_key" => (1, Field::SemanticScholarKey),
                    "fulltext.core_key" => (2, Field::CoreKey),
                    _ => return div(),
                };
                let input = &self.inputs[index];
                let state = self.state.clone();
                let input_for_click = input.clone();
                div()
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .child(div().flex_1().min_w_0().child(input.clone()))
                    .child(
                        button(id, zn_ui_theme::tr(zn_i18n::MsgId::CommonSave).as_ref(), Some("save"), ButtonVariant::Outline, 28., theme)
                            .on_click(move |_, _, cx| {
                                let draft = input_for_click.read(cx).text().to_owned();
                                state.update(cx, |s, cx| field.save(s, &draft, cx));
                            }),
                    )
            }
        };
        setting_row_block(
            crate::sections::localized_setting_label(meta).as_ref(),
            crate::sections::localized_setting_description(meta).as_deref(),
            last,
            control.into_any_element(),
            theme,
        )
    }

    fn render_institution(&self, theme: &ThemeTokens, cx: &mut Context<SettingsView>) -> Div {
        let (has_access, configured, raw_institution, has_browser_proxy) = {
            let app = self.state.read(cx);
            let proxy_cfg = app.proxy_config();
            (
                app.has_institutional_access(),
                app.fulltext_settings.configured_institution().cloned(),
                app.fulltext_settings.institution.clone(),
                proxy_cfg.enabled && !proxy_cfg.proxies.is_empty(),
            )
        };

        let mut badges: Vec<(gpui::SharedString, BadgeTone)> = Vec::new();
        let status_title = if let Some(ref inst) = configured {
            if inst
                .openathens_domain
                .as_deref()
                .is_some_and(|s| !s.trim().is_empty())
            {
                badges.push((gpui::SharedString::new_static("OpenAthens"), BadgeTone::Primary));
            }
            if inst
                .shibboleth_entity_id
                .as_deref()
                .is_some_and(|s| !s.trim().is_empty())
            {
                badges.push((gpui::SharedString::new_static("Shibboleth"), BadgeTone::Primary));
            }
            if inst
                .proxy_prefix
                .as_deref()
                .is_some_and(|s| !s.trim().is_empty())
            {
                badges.push((gpui::SharedString::new_static("EZproxy"), BadgeTone::Primary));
            }
            if has_browser_proxy {
                badges.push((
                    zn_ui_theme::tr(zn_i18n::MsgId::SettingsFulltextBrowserProxy),
                    BadgeTone::Muted,
                ));
            }
            if inst.name.trim().is_empty() {
                zn_ui_theme::tr(zn_i18n::MsgId::SettingsFulltextCustomLibrarySetup)
            } else {
                gpui::SharedString::from(inst.name.clone())
            }
        } else if has_browser_proxy {
            badges.push((
                zn_ui_theme::tr(zn_i18n::MsgId::SettingsFulltextBrowserProxy),
                BadgeTone::Primary,
            ));
            zn_ui_theme::tr(zn_i18n::MsgId::SettingsFulltextProxyRulesActive)
        } else if let Some(ref inst) = raw_institution {
            if inst.name.trim().is_empty() {
                zn_ui_theme::tr(zn_i18n::MsgId::SettingsFulltextCustomLibrarySetup)
            } else {
                gpui::SharedString::from(inst.name.clone())
            }
        } else {
            zn_ui_theme::tr(zn_i18n::MsgId::SettingsFulltextNoInstitution)
        };

        let mut info_col = div().flex().flex_col().gap(px(4.)).min_w_0().child(
            div()
                .text_size(px(13. * theme.scale))
                .font_weight(FontWeight::MEDIUM)
                .text_color(if has_access {
                    theme.foreground
                } else {
                    theme.muted_foreground
                })
                .child(status_title),
        );
        if !badges.is_empty() {
            info_col = info_col.child(
                div()
                    .flex()
                    .flex_row()
                    .flex_wrap()
                    .items_center()
                    .gap(px(6.))
                    .children(
                        badges
                            .into_iter()
                            .map(|(label, tone)| status_badge(label, tone, theme)),
                    ),
            );
        }

        let mut actions = div().flex().flex_row().flex_none().items_center().gap(px(6.));
        if has_access {
            let state_for_signin = self.state.clone();
            actions = actions.child(
                button(
                    "fulltext-institution-signin",
                    zn_ui_theme::tr(zn_i18n::MsgId::SettingsSignInToLibrary),
                    Some("globe"),
                    ButtonVariant::Primary,
                    28.,
                    theme,
                )
                .on_click(move |_, _, cx| {
                    state_for_signin.update(cx, |s, cx| s.open_institution_sign_in(cx));
                }),
            );
        } else {
            actions = actions.child(
                button(
                    "fulltext-institution-signin",
                    zn_ui_theme::tr(zn_i18n::MsgId::SettingsSignInToLibrary),
                    Some("globe"),
                    ButtonVariant::Outline,
                    28.,
                    theme,
                )
                .opacity(0.45)
                .cursor_default(),
            );
        }
        if raw_institution.is_some() {
            actions = actions.child(
                button(
                    "fulltext-institution-clear",
                    zn_ui_theme::tr(zn_i18n::MsgId::CommonClear),
                    Some("x"),
                    ButtonVariant::Outline,
                    28.,
                    theme,
                )
                .on_click(cx.listener(|view, _ev, _window, cx| clear_institution(view, cx))),
            );
        }

        let mut status_card = div()
            .flex()
            .flex_col()
            .gap(px(6.))
            .rounded(px(theme.radius_lg))
            .border_1()
            .border_color(theme.border)
            .bg(theme.background)
            .px(px(12.))
            .py(px(10.))
            .child(
                div()
                    .flex()
                    .flex_row()
                    .flex_wrap()
                    .items_center()
                    .justify_between()
                    .gap(px(10.))
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap(px(8.))
                            .flex_1()
                            .min_w(px(160.))
                            .child(icon(
                                "building-2",
                                15.,
                                if has_access {
                                    theme.primary
                                } else {
                                    theme.muted_foreground
                                },
                            ))
                            .child(info_col),
                    )
                    .child(actions),
            );
        if !has_access {
            status_card = status_card.child(
                div()
                    .text_size(px(11.5 * theme.scale))
                    .text_color(theme.muted_foreground)
                    .child(zn_ui_theme::tr(zn_i18n::MsgId::SettingsFulltextSelectInstitution)),
            );
        }

        let query_trimmed = self.institution_query.read(cx).text().trim().to_owned();
        let search_btn: gpui::AnyElement = if self.searching_federation {
            div()
                .id("fulltext-institution-search-online")
                .flex()
                .flex_none()
                .h(px(theme.fixed_height(28.)))
                .items_center()
                .gap(px(6.))
                .rounded(px(theme.radius_md))
                .border_1()
                .border_color(theme.input)
                .bg(theme.background)
                .px(px(12.))
                .opacity(0.75)
                .cursor_default()
                .child(spinner(13., theme.muted_foreground))
                .child(
                    div()
                        .text_size(px(12.5 * theme.scale))
                        .text_color(theme.muted_foreground)
                        .whitespace_nowrap()
                        .child(zn_ui_theme::tr(zn_i18n::MsgId::SettingsSearchingEllipsis)),
                )
                .into_any_element()
        } else {
            let btn = button(
                "fulltext-institution-search-online",
                zn_ui_theme::tr(zn_i18n::MsgId::SettingsSearchOnline),
                Some("search"),
                ButtonVariant::Outline,
                28.,
                theme,
            );
            if query_trimmed.is_empty() {
                btn.opacity(0.5).cursor_default().into_any_element()
            } else {
                btn.on_click(cx.listener(|view, _ev, _window, cx| {
                    let query = view.fulltext.institution_query.read(cx).text().to_owned();
                    start_federation_search(view, query, cx);
                }))
                .into_any_element()
            }
        };

        let search_row = div()
            .flex()
            .flex_row()
            .items_center()
            .gap(px(8.))
            .child(div().flex_1().min_w_0().child(self.institution_query.clone()))
            .child(search_btn);

        let mut container = div()
            .flex()
            .flex_col()
            .gap(px(10.))
            .child(status_card)
            .child(search_row);

        if !self.search_hits.is_empty() {
            let hover_bg = with_alpha(theme.accent, 0.7);
            let mut list = div()
                .flex()
                .flex_col()
                .rounded(px(theme.radius_lg))
                .border_1()
                .border_color(theme.border)
                .bg(theme.background)
                .overflow_hidden();

            for (idx, hit) in self.search_hits.iter().take(MAX_VISIBLE_HITS).enumerate() {
                if idx > 0 {
                    list = list.child(divider(theme));
                }
                let hit_for_click = hit.clone();
                let source_label = if hit.source == "preset" {
                    zn_ui_theme::tr(zn_i18n::MsgId::SettingsFulltextBuiltIn)
                } else {
                    zn_ui_theme::tr(zn_i18n::MsgId::SettingsFulltextFederation)
                };
                let mut pills = div()
                    .flex()
                    .flex_row()
                    .flex_wrap()
                    .flex_none()
                    .items_center()
                    .gap(px(4.));
                for method in &hit.methods {
                    pills = pills.child(status_badge(
                        method_badge_label(method).to_owned(),
                        BadgeTone::Primary,
                        theme,
                    ));
                }
                pills = pills.child(status_badge(source_label, BadgeTone::Muted, theme));

                list = list.child(
                    div()
                        .id(("fulltext-institution-hit", idx))
                        .flex()
                        .flex_row()
                        .flex_wrap()
                        .items_center()
                        .justify_between()
                        .gap(px(8.))
                        .px(px(10.))
                        .py(px(8.))
                        .cursor_pointer()
                        .hover(move |s| s.bg(hover_bg))
                        .on_click(cx.listener(move |view, _ev, _window, cx| {
                            apply_institution_hit(view, hit_for_click.clone(), cx);
                        }))
                        .child(
                            div()
                                .flex_1()
                                .min_w(px(140.))
                                .text_size(px(13. * theme.scale))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(theme.foreground)
                                .child(hit.name.clone()),
                        )
                        .child(pills),
                );
            }

            if self.search_hits.len() > MAX_VISIBLE_HITS {
                let shown_s = MAX_VISIBLE_HITS.to_string();
                let total_s = self.search_hits.len().to_string();
                list = list.child(divider(theme)).child(
                    div()
                        .px(px(10.))
                        .py(px(6.))
                        .text_size(px(11.5 * theme.scale))
                        .text_color(theme.muted_foreground)
                        .child(zn_ui_theme::tr_args(
                            zn_i18n::MsgId::SettingsFulltextShowingMatches,
                            &[("shown", shown_s.as_str()), ("total", total_s.as_str())],
                        )),
                );
            }

            container = container.child(list);
        } else if self.searching_federation {
            container = container.child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(6.))
                    .text_size(px(12. * theme.scale))
                    .text_color(theme.muted_foreground)
                    .child(spinner(13., theme.muted_foreground))
                    .child(zn_ui_theme::tr(zn_i18n::MsgId::SettingsFulltextSearchingDir)),
            );
        } else if !query_trimmed.is_empty() {
            let empty_msg = if self.last_online_query.as_deref() == Some(query_trimmed.as_str()) {
                zn_ui_theme::tr(zn_i18n::MsgId::SettingsFulltextNoMatchingInstitutions)
            } else {
                zn_ui_theme::tr(zn_i18n::MsgId::SettingsFulltextNoBuiltinMatches)
            };
            container = container.child(
                div()
                    .text_size(px(12. * theme.scale))
                    .text_color(theme.muted_foreground)
                    .child(empty_msg),
            );
        }

        container
    }

    fn render_institution_field(
        &self,
        id: &'static str,
        input: &Entity<ZnTextInput>,
        field: InstitutionField,
        theme: &ThemeTokens,
    ) -> Div {
        let state = self.state.clone();
        let input_for_click = input.clone();
        div()
            .flex()
            .items_center()
            .gap(px(8.))
            .child(div().flex_1().min_w_0().child(input.clone()))
            .child(
                button(id, zn_ui_theme::tr(zn_i18n::MsgId::CommonSave).as_ref(), Some("save"), ButtonVariant::Outline, 28., theme).on_click(
                    move |_, _, cx| {
                        let draft = input_for_click.read(cx).text().to_owned();
                        state.update(cx, |s, cx| field.save(s, &draft, cx));
                    },
                ),
            )
    }

    fn render_proxy_prefix_field(
        &self,
        id: &'static str,
        theme: &ThemeTokens,
        cx: &mut Context<SettingsView>,
    ) -> Div {
        let active_rules = {
            let proxy_cfg = self.state.read(cx).proxy_config();
            if proxy_cfg.enabled {
                proxy_cfg.proxies.len()
            } else {
                0
            }
        };
        let hint = if active_rules > 0 {
            let n_s = active_rules.to_string();
            zn_ui_theme::tr_plural(
                zn_i18n::MsgId::SettingsFulltextProxyRulesCount,
                active_rules as u64,
                &[("n", n_s.as_str())],
            )
        } else {
            zn_ui_theme::tr(zn_i18n::MsgId::SettingsFulltextProxyManagedHint)
        };

        div()
            .flex()
            .flex_col()
            .gap(px(8.))
            .child(self.render_institution_field(
                id,
                &self.proxy_prefix_input,
                InstitutionField::ProxyPrefix,
                theme,
            ))
            .child(
                div()
                    .flex()
                    .flex_row()
                    .flex_wrap()
                    .items_center()
                    .justify_between()
                    .gap(px(8.))
                    .child(
                        div()
                            .text_size(px(11.5 * theme.scale))
                            .text_color(theme.muted_foreground)
                            .child(hint),
                    )
                    .child(
                        button(
                            "fulltext-manage-proxies",
                            zn_ui_theme::tr(zn_i18n::MsgId::SettingsManageBrowserProxies),
                            Some("arrow-right"),
                            ButtonVariant::Ghost,
                            26.,
                            theme,
                        )
                        .on_click(cx.listener(|view, _ev, _window, cx| {
                            view.select_section(SectionId::General, cx);
                        })),
                    ),
            )
    }

    fn render_sources(&self, theme: &ThemeTokens, cx: &mut Context<SettingsView>) -> Div {
        let settings = &self.state.read(cx).fulltext_settings;
        let order = settings.ordered_sources();
        let rows = order.iter().copied().enumerate().map(|(index, source)| {
            let enabled = !settings.disabled.contains(&source);
            let state = self.state.clone();
            let mut controls = div().flex().gap(px(6.)).items_center().child(
                toggle_switch(source.id(), enabled, theme).on_click(move |_, _, cx| {
                    state.update(cx, |s, cx| {
                        let disabled = &mut s.fulltext_settings.disabled;
                        if disabled.contains(&source) {
                            disabled.retain(|entry| *entry != source);
                        } else {
                            disabled.push(source);
                        }
                        s.save_prefs_now();
                        cx.notify();
                    });
                }),
            );
            if index > 0 {
                controls = controls.child(self.move_button(source, -1, theme));
            }
            if index + 1 < order.len() {
                controls = controls.child(self.move_button(source, 1, theme));
            }
            let source_label: gpui::SharedString = match source {
                FullTextSource::BioRxiv => zn_ui_theme::tr(zn_i18n::MsgId::SettingsFulltextSrcBiorxiv),
                FullTextSource::ItemPage => zn_ui_theme::tr(zn_i18n::MsgId::SettingsFulltextSrcItemPage),
                _ => gpui::SharedString::new_static(source.label()),
            };
            setting_row(
                &source_label,
                None,
                index + 1 == order.len(),
                controls.into_any_element(),
                theme,
            )
        });
        div().flex().flex_col().children(rows)
    }

    fn move_button(
        &self,
        source: FullTextSource,
        offset: isize,
        theme: &ThemeTokens,
    ) -> impl IntoElement {
        let (label, id) = if offset < 0 {
            (zn_ui_theme::tr(zn_i18n::MsgId::SettingsBtnUp), 1usize)
        } else {
            (zn_ui_theme::tr(zn_i18n::MsgId::SettingsBtnDown), 2usize)
        };
        let state = self.state.clone();
        button(
            (source.id(), id),
            label,
            None,
            ButtonVariant::Outline,
            24.,
            theme,
        )
        .on_click(move |_, _, cx| {
            state.update(cx, |s, cx| {
                let mut order = s.fulltext_settings.ordered_sources();
                let Some(index) = order.iter().position(|entry| *entry == source) else {
                    return;
                };
                let Some(target) = index
                    .checked_add_signed(offset)
                    .filter(|&i| i < order.len())
                else {
                    return;
                };
                order.swap(index, target);
                s.fulltext_settings.order = order;
                s.save_prefs_now();
                cx.notify();
            });
        })
    }
}
