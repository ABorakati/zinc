use gpui::{
    AppContext, Context, Div, Entity, IntoElement, ParentElement, StatefulInteractiveElement,
    Styled, Subscription, div, px,
};
use zn_services::fulltext_sources::{FullTextSettings, FullTextSource};
use zn_ui_state::AppState;
use zn_ui_theme::{ButtonVariant, TextInputEvent, ThemeTokens, ZnTextInput, button, toggle_switch};

use crate::controls::{setting_row, setting_row_block};
use crate::sections::SettingMeta;
use crate::view::SettingsView;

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

pub(crate) struct FullTextSection {
    state: Entity<AppState>,
    inputs: [Entity<ZnTextInput>; 3],
    _subscriptions: Vec<Subscription>,
}

impl FullTextSection {
    pub(crate) fn new(state: Entity<AppState>, cx: &mut Context<SettingsView>) -> Self {
        let mut settings = state.read(cx).fulltext_settings.clone();
        let mut subscriptions = Vec::new();
        let inputs =
            [
                (Field::Email, "you@example.org"),
                (Field::SemanticScholarKey, "Paste an API key"),
                (Field::CoreKey, "Paste an API key"),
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
                    move |_, _, event: &TextInputEvent, cx| zn_ui_theme::hot_call(|| match event {
                        TextInputEvent::Submit(text) => {
                            state.update(cx, |s, cx| field.save(s, text, cx))
                        }
                        _ => cx.notify(),
                    }),
                ));
                input
            });
        Self {
            state,
            inputs,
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
                let draft = input.read(cx).text().to_owned();
                div()
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .child(div().flex_1().min_w_0().child(input.clone()))
                    .child(
                        button(id, "Save", Some("save"), ButtonVariant::Outline, 28., theme).on_click(
                            move |_, _, cx| state.update(cx, |s, cx| field.save(s, &draft, cx)),
                        ),
                    )
            }
        };
        setting_row_block(
            meta.label,
            meta.description,
            last,
            control.into_any_element(),
            theme,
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
            setting_row(
                source.label(),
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
            ("Up", 1usize)
        } else {
            ("Down", 2usize)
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
