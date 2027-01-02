//! The question before Zinc changes how it backs up the library before a sync. It can be cancelled
//! at once, and accepted after a few seconds.

use std::time::Duration;

use gpui::prelude::*;
use gpui::{Context, HighlightStyle, IntoElement, ParentElement, SharedString, Styled, StyledText, Task, div, px};
use zn_i18n::MsgId;
use zn_ui_state::BackupQuestion;
use zn_ui_theme::{ButtonVariant, LogicalStyled, ThemeTokens, button, list_checkbox, tr, tr_args};

use super::{OverlayHostView, dialog_description, dialog_title};

const SECONDS: u32 = 5;
/// Shown in the font for code.
const COMMAND: &str = "zinc backup-library";

/// What the person has done in the dialog so far.
pub(super) struct BackupAnswers {
    /// The seconds until the change can be accepted.
    wait: u32,
    own_backups: bool,
    delete: bool,
    _tick: Option<Task<()>>,
}

impl Default for BackupAnswers {
    fn default() -> Self {
        Self { wait: SECONDS, own_backups: false, delete: false, _tick: None }
    }
}

impl BackupAnswers {
    pub(super) fn asked(cx: &mut Context<OverlayHostView>) -> Self {
        let tick = cx.spawn(async move |this, cx| {
            for left in (0..SECONDS).rev() {
                cx.background_executor().timer(Duration::from_secs(1)).await;
                let shown = this.update(cx, |this, cx| {
                    this.backup_answers.wait = left;
                    cx.notify();
                });
                if shown.is_err() {
                    return;
                }
            }
        });
        Self { _tick: Some(tick), ..Self::default() }
    }
}

pub(super) fn title(question: &BackupQuestion) -> SharedString {
    tr(match question {
        BackupQuestion::TurnOff { .. } => MsgId::SettingsBackupOffTitle,
        BackupQuestion::ExcludeCacheData => MsgId::SettingsBackupExcludeTitle,
    })
}

impl OverlayHostView {
    pub(super) fn render_backup_question(
        &self,
        question: BackupQuestion,
        theme: &ThemeTokens,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let (body, confirm) = match &question {
            BackupQuestion::TurnOff { .. } => (MsgId::SettingsBackupOffPrompt, MsgId::SettingsBackupTurnOff),
            BackupQuestion::ExcludeCacheData => {
                (MsgId::SettingsBackupExcludePrompt, MsgId::SettingsBackupExcludeConfirm)
            }
        };
        let recommended = (question == BackupQuestion::ExcludeCacheData)
            .then(|| dialog_description(tr(MsgId::SettingsBackupExcludeRecommend), theme));
        let own_backups = matches!(question, BackupQuestion::TurnOff { .. }).then(|| {
            self.render_box(
                "backup-change-own",
                tr(MsgId::SettingsBackupOwn),
                self.backup_answers.own_backups,
                |answers| &mut answers.own_backups,
                theme,
                cx,
            )
        });
        let delete = match &question {
            BackupQuestion::TurnOff { size: Some(size) } => Some(self.render_box(
                "backup-change-delete",
                tr_args(MsgId::SettingsBackupDeleteSync, &[("size", size.as_str())]),
                self.backup_answers.delete,
                |answers| &mut answers.delete,
                theme,
                cx,
            )),
            _ => None,
        };
        let title = title(&question);
        let wait = self.backup_answers.wait;
        let label = tr(confirm);
        let label = if wait > 0 { format!("{label} ({wait})").into() } else { label };
        let confirm = button("backup-change-confirm", label, None, ButtonVariant::Primary, 30., theme)
            .debug_selector(|| "backup-change-confirm".into());
        let confirm = if wait > 0 || (own_backups.is_some() && !self.backup_answers.own_backups) {
            confirm.opacity(0.5).cursor_default()
        } else {
            confirm.on_click(cx.listener(move |this, _, _, cx| this.accept_backup_change(&question, cx)))
        };
        div()
            .flex()
            .flex_col()
            .gap(px(12.))
            .w_full()
            .child(dialog_title(title, theme))
            .child(dialog_description(tr(body), theme))
            .children(recommended)
            .children(own_backups)
            .children(delete)
            .child(
                div()
                    .mt(px(4.))
                    .flex()
                    .flex_row_dir(theme.dir)
                    .items_center()
                    .flex_wrap()
                    .justify_end()
                    .gap(px(8.))
                    .child(
                        button(
                            "backup-change-cancel",
                            tr(MsgId::SecurityCancel),
                            None,
                            ButtonVariant::Outline,
                            30.,
                            theme,
                        )
                        .debug_selector(|| "backup-change-cancel".into())
                        .on_click(cx.listener(|this, _, _, cx| this.close_dialog(cx))),
                    )
                    .child(confirm),
            )
    }

    fn render_box(
        &self,
        id: &'static str,
        label: SharedString,
        ticked: bool,
        answer: fn(&mut BackupAnswers) -> &mut bool,
        theme: &ThemeTokens,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let line = px(21. * theme.scale);
        let command = label.find(COMMAND).map(|at| at..at + COMMAND.len());
        let text = StyledText::new(label.clone())
            .with_highlights(command.clone().map(|range| (range, HighlightStyle::default())))
            .with_font_family_overrides(command.map(|range| (range, theme.font_mono.clone())));
        let change = move |this: &mut Self, cx: &mut Context<Self>| {
            let answer = answer(&mut this.backup_answers);
            *answer = !*answer;
            cx.notify();
        };
        div()
            .flex()
            .flex_row_dir(theme.dir)
            .items_start()
            .gap(px(8.))
            .child(
                // As high as one line of the label, so that the box stands beside the first one.
                div().flex().items_center().h(line).child(
                    list_checkbox(id, ticked, false, theme)
                        .aria_label(label.clone())
                        .debug_selector(move || id.into())
                        .on_click(cx.listener(move |this, _, _, cx| change(this, cx))),
                ),
            )
            .child(
                div()
                    .id(SharedString::from(format!("{id}-label")))
                    .flex_1()
                    .min_w_0()
                    .text_size(px(13. * theme.scale))
                    .line_height(line)
                    .text_color(theme.popover_foreground)
                    .cursor_pointer()
                    .child(text)
                    .on_click(cx.listener(move |this, _, _, cx| change(this, cx))),
            )
    }

    fn accept_backup_change(&mut self, question: &BackupQuestion, cx: &mut Context<Self>) {
        let delete = self.backup_answers.delete;
        self.state.update(cx, |state, cx| {
            state.open_dialog = None;
            // The browser version has no such backups.
            #[cfg(not(target_arch = "wasm32"))]
            match question {
                BackupQuestion::TurnOff { .. } => state.set_backup_before_sync(false, delete, cx),
                BackupQuestion::ExcludeCacheData => state.set_backups_exclude_cache_data(true, cx),
            }
            #[cfg(target_arch = "wasm32")]
            let _ = (question, delete);
            cx.notify();
        });
    }
}
