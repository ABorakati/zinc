use gpui::{
    AppContext, Context, Div, Entity, InteractiveElement, IntoElement, ParentElement, StatefulInteractiveElement,
    Styled, Subscription, div, px,
};
use zn_i18n::MsgId;
use zn_ui_state::{AppState, MenuAction, ToastKind};
use zn_ui_theme::{ButtonVariant, TextInputEvent, ThemeTokens, ZnTextInput, button, tr};

use crate::controls::{BadgeTone, setting_row, setting_row_block, status_badge};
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
        let label = crate::sections::localized_setting_label(meta);
        let description = crate::sections::localized_setting_description(meta);
        let control = match meta.id {
            "files.index_pdf_pages" => div().w(px(110.)).child(self.pages.clone()),
            "files.index_characters" => div().w(px(110.)).child(self.characters.clone()),
            _ => return setting_row_block(label.as_ref(), description.as_deref(), last, self.render_maintenance(theme, cx).into_any_element(), theme),
        };
        setting_row(label.as_ref(), description.as_deref(), last, control.into_any_element(), theme)
    }

    /// The state of the index at the start, and the buttons at the end, as in the row for syncing.
    fn render_maintenance(&self, theme: &ThemeTokens, cx: &mut Context<SettingsView>) -> Div {
        let status = self.state.read(cx).fulltext_index_status();
        let can_stop = self.state.read(cx).can_stop_search_index();
        let running = status.is_some();
        let entry = |id: &'static str, label: MsgId, enabled: bool, run: fn(&mut AppState, &mut Context<AppState>)| {
            let state = self.state.clone();
            let entry = button(id, tr(label), None, ButtonVariant::Outline, 28., theme).debug_selector(move || id.into());
            if enabled {
                entry.on_click(move |_, _, cx| state.update(cx, run))
            } else {
                entry.opacity(0.5).cursor_default()
            }
        };
        let buttons = div()
            .flex()
            .flex_wrap()
            .items_center()
            .gap(px(8.))
            .children(running.then(|| entry("stop-search-index", MsgId::CommonStop, can_stop, |s, cx| s.stop_search_index(cx))))
            .child(entry("index-missing", MsgId::SettingsBtnIndexMissing, !running, |s, cx| {
                s.run_menu_action(MenuAction::IndexMissingFiles, cx);
            }))
            .child(entry("rebuild-search", MsgId::SettingsBtnRebuild, !running, |s, cx| {
                s.run_menu_action(MenuAction::RebuildSearchIndex, cx);
            }));
        div()
            .flex()
            .flex_wrap()
            .items_center()
            .justify_between()
            .gap(px(10.))
            .w_full()
            .min_w_0()
            .child(
                div()
                    .min_w_0()
                    .max_w_full()
                    .overflow_hidden()
                    .children(status.map(|status| status_badge(status, BadgeTone::Primary, theme))),
            )
            .child(buttons)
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
