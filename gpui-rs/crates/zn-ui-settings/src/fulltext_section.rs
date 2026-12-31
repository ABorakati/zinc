use gpui::{
    AppContext, Context, Div, Entity, IntoElement, ParentElement, StatefulInteractiveElement,
    Styled, Subscription, div, px,
};
use zn_ui_state::{AppState, MenuAction, ToastKind};
use zn_ui_theme::{ButtonVariant, TextInputEvent, ThemeTokens, ZnTextInput, button};

use crate::controls::setting_row;
use crate::sections::SettingMeta;
use crate::view::SettingsView;

pub(crate) struct FulltextSettings {
    state: Entity<AppState>,
    pages: Entity<ZnTextInput>,
    characters: Entity<ZnTextInput>,
    _subscriptions: [Subscription; 2],
}

impl FulltextSettings {
    pub(crate) fn new(state: Entity<AppState>, cx: &mut Context<SettingsView>) -> Self {
        let (pages, characters) = state.read(cx).fulltext_index_limits();
        let pages = cx.new(|cx| {
            ZnTextInput::new(zn_ui_theme::tr(zn_i18n::MsgId::SettingsFulltextPdfPagesPh), cx)
                .with_value(pages.to_string())
                .with_bordered()
                .with_font_size(12.5)
        });
        let characters = cx.new(|cx| {
            ZnTextInput::new(zn_ui_theme::tr(zn_i18n::MsgId::SetRowFilesIndexCharactersLbl), cx)
                .with_value(characters.to_string())
                .with_bordered()
                .with_font_size(12.5)
        });
        Self {
            _subscriptions: [
                subscribe(&pages, state.clone(), true, cx),
                subscribe(&characters, state.clone(), false, cx),
            ],
            state,
            pages,
            characters,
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
            "files.index_pdf_pages" => div().w(px(110.)).child(self.pages.clone()),
            "files.index_characters" => div().w(px(110.)).child(self.characters.clone()),
            _ => {
                let rebuild = self.state.clone();
                let missing = self.state.clone();
                if let Some(status) = self.state.read(cx).fulltext_index_status() {
                    div().child(status)
                } else {
                    div()
                        .flex()
                        .gap(px(6.))
                        .child(
                            button("index-missing", zn_ui_theme::tr(zn_i18n::MsgId::SettingsBtnIndexMissing).as_ref(), None, ButtonVariant::Outline, 28., theme)
                                .on_click(move |_, _, cx| {
                                    missing.update(cx, |s, cx| s.run_menu_action(MenuAction::IndexMissingFiles, cx));
                                }),
                        )
                        .child(
                            button("rebuild-search", zn_ui_theme::tr(zn_i18n::MsgId::SettingsBtnRebuild).as_ref(), None, ButtonVariant::Outline, 28., theme)
                                .on_click(move |_, _, cx| {
                                    rebuild.update(cx, |s, cx| s.run_menu_action(MenuAction::RebuildSearchIndex, cx));
                                }),
                        )
                }
            }
        };
        setting_row(crate::sections::localized_setting_label(meta).as_ref(), crate::sections::localized_setting_description(meta).as_deref(), last, control.into_any_element(), theme)
    }
}

fn subscribe(
    input: &Entity<ZnTextInput>,
    state: Entity<AppState>,
    pages: bool,
    cx: &mut Context<SettingsView>,
) -> Subscription {
    cx.subscribe(input, move |_, _, event: &TextInputEvent, cx| zn_ui_theme::hot_call(|| {
        let TextInputEvent::Submit(text) = event else {
            return;
        };
        state.update(cx, |s, cx| {
            let Ok(value) = text.trim().parse::<usize>() else {
                s.toast(
                    zn_ui_theme::tr(zn_i18n::MsgId::SettingsFulltextWholeNumberErr),
                    None,
                    ToastKind::Error,
                    cx,
                );
                return;
            };
            let (old_pages, old_characters) = s.fulltext_index_limits();
            let (pages, characters) = if pages {
                (value, old_characters)
            } else {
                (old_pages, value)
            };
            s.set_fulltext_index_limits(pages, characters, cx);
        });
    }))
}
