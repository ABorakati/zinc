//! The confirmation dialogs for the destructive list actions in
//! `gpui-ui/src/features/maintenance/ops.ts`: "Delete Permanently", moving several
//! items to the Trash, "Remove Item from Collection", and deleting every automatic
//! tag. Each one only asks; the work happens in `zn_ui_state` once the user accepts.

use gpui::prelude::*;
use gpui::{div, px, Context, IntoElement, ParentElement, Styled};
use zn_ui_state::TrashConfirm;
use zn_ui_theme::{button, ButtonVariant, LogicalStyled, ThemeTokens};

use super::{dialog_description, dialog_title, OverlayHostView};

impl OverlayHostView {
    pub(crate) fn render_trash_confirm(
        &self,
        action: TrashConfirm,
        theme: &ThemeTokens,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let title = action.title();
        let body = action.body();
        let confirm_label = action.confirm_label();
        let danger = action.danger();

        div()
            .flex()
            .flex_col()
            .gap(px(12.))
            .w_full()
            .child(dialog_title(&title, theme))
            .child(dialog_description(&body, theme))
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
                            "dialog-cancel-btn",
                            zn_ui_theme::tr(zn_i18n::MsgId::SecurityCancel),
                            None,
                            ButtonVariant::Outline,
                            30.,
                            theme,
                        )
                        .on_click(cx.listener(|this, _, _, cx| this.close_dialog(cx))),
                    )
                    .child(
                        button(
                            "dialog-confirm-action",
                            confirm_label,
                            None,
                            if danger {
                                ButtonVariant::Danger
                            } else {
                                ButtonVariant::Primary
                            },
                            30.,
                            theme,
                        )
                        .on_click(cx.listener(move |this, _, _, cx| {
                            let act = action.clone();
                            this.state.update(cx, |st, cx| {
                                st.open_dialog = None;
                                st.confirm_trash_action(&act, cx);
                            });
                        })),
                    ),
            )
    }
}
