//! The dialog for a tag that the list shows with a check box: which tag, and under which title.

use gpui::{Context, IntoElement, Role, div, prelude::*, px};
use zn_i18n::MsgId;
use zn_ui_state::ViewMode;
use zn_ui_state::backend::tag_columns::suggested_title;
use zn_ui_theme::rtl::LogicalStyled as _;
use zn_ui_theme::{ButtonVariant, ThemeTokens, button, tr};

use crate::OverlayHostView;
use crate::overlays::{dialog_description, dialog_field_label, dialog_title};
use crate::tag_pills::{compute_visible_tags_top, more_tags, no_tags, tag_pill, tag_pills};

/// The List view has no columns.
pub(crate) fn heading(exists: bool, view: ViewMode) -> MsgId {
    match (view, exists) {
        (ViewMode::Table, false) => MsgId::TagColumnDialogAdd,
        (ViewMode::Table, true) => MsgId::TagColumnDialogEdit,
        (ViewMode::Cards, false) => MsgId::TagColumnDialogAddToCards,
        (ViewMode::Cards, true) => MsgId::TagColumnDialogEditOnCards,
    }
}

impl OverlayHostView {
    pub(crate) fn open_tag_column(&mut self, tag: Option<&str>, cx: &mut Context<Self>) {
        let title = tag.and_then(|tag| {
            let id = format!("tag:{tag}");
            self.state.read(cx).tag_column(&id).map(|column| column.title.clone())
        });
        let tag = tag.unwrap_or_default().to_owned();
        self.tag_title_suggested = suggested_title(&tag);
        self.tag_typed.clear();
        for (input, text) in [(&self.dialog_input, tag), (&self.secondary_input, title.unwrap_or_default())] {
            input.update(cx, |input, cx| {
                input.set_placeholder("", cx);
                input.set_text(text, cx);
            });
        }
        self.needs_input_focus = true;
    }

    /// The title follows the tag until the user writes another one.
    pub(crate) fn suggest_tag_title(&mut self, cx: &mut Context<Self>) {
        let suggestion = suggested_title(self.dialog_input.read(cx).text());
        let before = std::mem::replace(&mut self.tag_title_suggested, suggestion.clone());
        if self.secondary_input.read(cx).text() == before {
            self.secondary_input.update(cx, |input, cx| input.set_text(suggestion, cx));
        }
    }

    pub(crate) fn submit_tag_column(&mut self, old: Option<&str>, tag: &str, cx: &mut Context<Self>) {
        if tag.is_empty() {
            return;
        }
        let title = self.secondary_input.read(cx).text().to_owned();
        self.state.update(cx, |st, cx| {
            st.open_dialog = None;
            st.save_tag_column(old, tag, &title, cx);
        });
    }

    pub(crate) fn render_tag_column_dialog(
        &self,
        old: Option<&str>,
        theme: &ThemeTokens,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let chosen = self.dialog_input.read(cx).text().trim().to_owned();
        let st = self.state.read(cx);
        let (has_tags, total, tags) = compute_visible_tags_top(st, &self.tag_typed.to_ascii_lowercase());
        let (loading, colors, view) = (st.tags_loading, st.tag_colors.clone(), st.view_mode);
        let mut list = tag_pills();
        if tags.is_empty() {
            list = list.child(no_tags(loading, has_tags, theme));
        }
        for (idx, known) in tags.iter().enumerate() {
            let tag = known.tag.clone();
            let pill = tag_pill("tag-column-tag", idx, &tag, tag == chosen, &colors, theme)
                .role(Role::Button)
                .aria_label(tag.clone())
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.dialog_input.update(cx, |input, cx| input.set_text(tag.clone(), cx));
                    this.suggest_tag_title(cx);
                    cx.notify();
                }));
            list = list.child(pill);
        }
        // The same height for every number of tags, so that the buttons stay where they are.
        let list = div()
            .id("tag-column-tags")
            .debug_selector(|| "tag-column-tags".into())
            .w_full()
            .h(px(crate::grow(theme.scale, 190.)))
            .flex_none()
            .overflow_y_scroll()
            .rounded(px(theme.radius_md))
            .border_1()
            .border_color(theme.border)
            .p(px(8.))
            .child(list.children(more_tags(total, theme)));

        let confirm = if old.is_some() { MsgId::CommonSave } else { MsgId::CommonAdd };
        let description = match view {
            ViewMode::Table => MsgId::TagColumnDialogDesc,
            ViewMode::Cards => MsgId::TagColumnDialogDescCards,
        };
        let remove = old.map(|tag| {
            let tag = tag.to_owned();
            button("tag-column-remove", tr(MsgId::CommonRemove), None, ButtonVariant::Outline, 30., theme)
                .debug_selector(|| "tag-column-remove".into())
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.state.update(cx, |st, cx| {
                        st.open_dialog = None;
                        st.remove_tag_column(&tag, cx);
                    });
                }))
        });
        let buttons = div()
            .mt(px(4.))
            .flex()
            .flex_row_dir(theme.dir)
            .flex_wrap()
            .items_center()
            .gap(px(8.))
            .children(remove)
            .child(div().flex_1())
            .child(
                button("dialog-cancel-btn", tr(MsgId::CommonCancel), None, ButtonVariant::Outline, 30., theme)
                    .debug_selector(|| "dialog-cancel-btn".into())
                    .on_click(cx.listener(|this, _, _, cx| this.close_dialog(cx))),
            )
            .child(
                button("dialog-confirm-btn", tr(confirm), None, ButtonVariant::Primary, 30., theme)
                    .debug_selector(|| "dialog-confirm-btn".into())
                    .when(chosen.is_empty(), |d| d.opacity(0.55))
                    .on_click(cx.listener(|this, _, _, cx| this.submit_active_dialog(cx))),
            );

        div()
            .debug_selector(|| "tag-column-dialog".into())
            .flex()
            .flex_col()
            .gap(px(12.))
            .w_full()
            .child(dialog_title(tr(heading(old.is_some(), view)), theme))
            .child(dialog_description(tr(description), theme))
            .when(old.is_some(), |d| d.child(dialog_description(tr(MsgId::TagColumnDialogRemoveHint), theme)))
            .child(dialog_field_label(&tr(MsgId::ColTitle), theme, self.secondary_input.clone()))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(6.))
                    .child(
                        div()
                            .debug_selector(|| "tag-column-field".into())
                            .child(dialog_field_label(&tr(MsgId::TagColumnDialogTag), theme, self.dialog_input.clone())),
                    )
                    .child(list),
            )
            .child(buttons)
    }
}
