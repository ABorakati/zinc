//! The questions that come up while items are added (`gpui-ui/src/features/additems`): an item that is
//! already in the library, which of several found items to add, and the parent of a standalone
//! attachment or note. Each one only asks; the work happens in `zn_ui_state` once the user answers.

use gpui::prelude::*;
use gpui::{
    div, px, AnyElement, Context, Div, FontWeight, InteractiveElement, IntoElement, ParentElement,
    SharedString, Styled,
};
use zn_ui_state::{
    AddItemsDialog, AddItemsPrompt, ChoosePrompt, CopyToPrompt, CreateParentPrompt, DuplicateChoice,
    DuplicatePrompt,
};
use zn_i18n::MsgId;
use zn_ui_theme::bidi::auto_bidi;
use zn_ui_theme::{button, icon, item_type_icon, tr, with_alpha, ButtonVariant, LogicalStyled as _, ThemeTokens};

use super::{dialog_description, dialog_title, OverlayHostView, NEW_ITEM_TYPES};

fn small_text(text: impl Into<SharedString>, theme: &ThemeTokens) -> impl IntoElement {
    div()
        .text_size(px(12. * theme.scale))
        .text_color(theme.muted_foreground)
        .child(text.into())
}

fn check_box(ticked: bool, theme: &ThemeTokens) -> Div {
    let check = div()
        .flex()
        .flex_none()
        .size(px(16.))
        .items_center()
        .justify_center()
        .rounded(px(theme.radius_sm))
        .border_1();
    if ticked {
        check
            .border_color(theme.primary)
            .bg(theme.primary)
            .child(icon("check", 11., theme.primary_foreground))
    } else {
        check.border_color(theme.border).bg(theme.background)
    }
}

fn waiting_text(waiting: usize) -> String {
    zn_ui_theme::tr_plural(
        zn_i18n::MsgId::ChromeAddMoreWaiting,
        waiting as u64,
        &[("count", zn_i18n::Arg::Int(waiting as i64))],
    )
    .to_string()
}

impl OverlayHostView {
    pub(crate) fn render_add_items_dialog(
        &self,
        dialog: AddItemsDialog,
        theme: &ThemeTokens,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let waiting = dialog.waiting();
        match &dialog.prompt {
            AddItemsPrompt::Duplicate(p) => self.render_duplicate_prompt(p, waiting, theme, cx),
            AddItemsPrompt::Choose(p) => self.render_choose_prompt(p, waiting, theme, cx),
            AddItemsPrompt::CreateParent(p) => self.render_create_parent_prompt(p, theme, cx),
            AddItemsPrompt::CopyTo(p) => self.render_copy_to_prompt(p, theme, cx),
        }
    }

    fn render_duplicate_prompt(
        &self,
        p: &DuplicatePrompt,
        waiting: usize,
        theme: &ThemeTokens,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let existing = if p.existing.title.is_empty() {
            zn_ui_theme::tr(zn_i18n::MsgId::ChromeAddAnItem).to_string()
        } else {
            format!("\u{201c}{}\u{201d}", p.existing.title)
        };
        let body = zn_ui_theme::tf(
            zn_i18n::MsgId::ChromeAddSameIdPrompt,
            &[
                ("existing", zn_i18n::Arg::Text(&existing)),
                ("id_kind", zn_i18n::Arg::Text(&p.existing.matched_on)),
            ],
        );
        let mut col = div()
            .flex()
            .flex_col()
            .gap(px(12.))
            .w_full()
            .child(dialog_title(zn_ui_theme::tr(zn_i18n::MsgId::ChromeAddItemsAlreadyInLibrary).as_ref(), theme))
            .child(dialog_description(&body, theme));
        if !p.title.is_empty() {
            col = col.child(small_text(
                zn_ui_theme::tf(
                    zn_i18n::MsgId::ChromeAddItemsFound,
                    &[("title", zn_i18n::Arg::Text(&p.title))],
                )
                .to_string(),
                theme,
            ));
        }
        if waiting > 0 {
            col = col.child(small_text(waiting_text(waiting), theme));
        }
        col.child(
            div()
                .mt(px(4.))
                .flex()
                .items_center()
                .flex_wrap()
                .justify_end()
                .gap(px(8.))
                .child(
                    button(
                        "add-items-duplicate-skip",
                        zn_ui_theme::tr(zn_i18n::MsgId::ChromeSkipBtn),
                        None,
                        ButtonVariant::Outline,
                        30.,
                        theme,
                    )
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.state.update(cx, |st, cx| {
                            st.answer_duplicate_prompt(DuplicateChoice::Skip, cx)
                        });
                    })),
                )
                .child(
                    button(
                        "add-items-duplicate-add",
                        zn_ui_theme::tr(zn_i18n::MsgId::ChromeAddAnywayBtn),
                        None,
                        ButtonVariant::Outline,
                        30.,
                        theme,
                    )
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.state.update(cx, |st, cx| {
                            st.answer_duplicate_prompt(DuplicateChoice::AddAnyway, cx)
                        });
                    })),
                )
                .child(
                    button(
                        "add-items-duplicate-open",
                        zn_ui_theme::tr(zn_i18n::MsgId::ChromeOpenExistingItem),
                        None,
                        ButtonVariant::Primary,
                        30.,
                        theme,
                    )
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.state.update(cx, |st, cx| {
                            st.answer_duplicate_prompt(DuplicateChoice::OpenExisting, cx)
                        });
                    })),
                ),
        )
        .into_any_element()
    }

    fn render_choose_prompt(
        &self,
        p: &ChoosePrompt,
        waiting: usize,
        theme: &ThemeTokens,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let selected = p.selected_count();
        let total = p.choices.len();
        let hover = with_alpha(theme.primary, 0.08);

        let mut list = div()
            .id("add-items-choice-list")
            .occlude()
            .flex()
            .flex_col()
            .gap(px(2.))
            .max_h(px(300.))
            .overflow_y_scroll()
            .rounded(px(theme.radius_lg))
            .border_1()
            .border_color(theme.border)
            .p(px(4.));
        for (idx, choice) in p.choices.iter().enumerate() {
            let ticked = choice.selected;
            let check = check_box(ticked, theme);
            let mut text = div()
                .flex()
                .flex_col()
                .flex_1()
                .min_w_0()
                .gap(px(1.))
                .child(
                    div()
                        .overflow_hidden()
                        .whitespace_nowrap()
                        .text_ellipsis()
                        .text_size(px(13. * theme.scale))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(theme.popover_foreground)
                        .child(SharedString::from(choice.title.clone())),
                );
            let mut detail = choice.detail.clone();
            if let Some(existing) = &choice.existing {
                if !detail.is_empty() {
                    detail.push_str(" · ");
                }
                detail.push_str(
                    zn_ui_theme::tf(
                        zn_i18n::MsgId::ChromeAddAlreadyInLib,
                        &[("reason", zn_i18n::Arg::Text(&existing.matched_on))],
                    )
                    .as_ref(),
                );
            }
            if !detail.is_empty() {
                text = text.child(
                    div()
                        .overflow_hidden()
                        .whitespace_nowrap()
                        .text_ellipsis()
                        .text_size(px(11.5 * theme.scale))
                        .text_color(theme.muted_foreground)
                        .child(SharedString::from(detail)),
                );
            }
            list = list.child(
                div()
                    .id(("add-items-choice", idx))
                    .flex()
                    .items_center()
                    .gap(px(10.))
                    .px(px(8.))
                    .py(px(6.))
                    .rounded(px(theme.radius_md))
                    .cursor_pointer()
                    .hover(move |s| s.bg(hover))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.state
                            .update(cx, |st, cx| st.toggle_add_choice(idx, cx));
                    }))
                    .child(check)
                    .child(text),
            );
        }

        let summary = zn_ui_theme::tf(
            zn_i18n::MsgId::ChromeAddSelectedOfTotal,
            &[
                ("selected", zn_i18n::Arg::Int(selected as i64)),
                ("total", zn_i18n::Arg::Int(total as i64)),
            ],
        );
        let add_label = if selected == 0 {
            zn_ui_theme::tr(zn_i18n::MsgId::CommonAdd)
        } else {
            zn_ui_theme::tr_plural(
                zn_i18n::MsgId::ChromeAddNItemsBtn,
                selected as u64,
                &[("count", zn_i18n::Arg::Int(selected as i64))],
            )
        };
        let mut col = div()
            .flex()
            .flex_col()
            .gap(px(12.))
            .w_full()
            .child(dialog_title(zn_ui_theme::tr(zn_i18n::MsgId::ChromeAddItemsChoose).as_ref(), theme))
            .child(dialog_description(zn_ui_theme::tr(zn_i18n::MsgId::ChromeSeveralItemsFound),
                theme,
            ))
            .child(list);
        if waiting > 0 {
            col = col.child(small_text(waiting_text(waiting), theme));
        }
        col.child(
            div()
                .mt(px(4.))
                .flex()
                .items_center()
                .flex_wrap()
                .justify_between()
                .gap(px(8.))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(8.))
                        .child(
                            button(
                                "add-items-choice-all",
                                zn_ui_theme::tr(zn_i18n::MsgId::MenuSelectAll),
                                None,
                                ButtonVariant::Ghost,
                                28.,
                                theme,
                            )
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.state
                                    .update(cx, |st, cx| st.select_all_add_choices(true, cx));
                            })),
                        )
                        .child(
                            button(
                                "add-items-choice-none",
                                zn_ui_theme::tr(zn_i18n::MsgId::ChromeSelectNoneBtn),
                                None,
                                ButtonVariant::Ghost,
                                28.,
                                theme,
                            )
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.state
                                    .update(cx, |st, cx| st.select_all_add_choices(false, cx));
                            })),
                        )
                        .child(small_text(summary, theme)),
                )
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(8.))
                        .child(
                            button(
                                "add-items-choice-cancel",
                                zn_ui_theme::tr(zn_i18n::MsgId::CommonCancel),
                                None,
                                ButtonVariant::Outline,
                                30.,
                                theme,
                            )
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.state.update(cx, |st, cx| st.skip_add_prompt(cx));
                            })),
                        )
                        .child(
                            button(
                                "add-items-choice-add",
                                add_label,
                                None,
                                ButtonVariant::Primary,
                                30.,
                                theme,
                            )
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.state.update(cx, |st, cx| st.confirm_add_choices(cx));
                            })),
                        ),
                ),
        )
        .into_any_element()
    }

    fn render_create_parent_prompt(
        &self,
        p: &CreateParentPrompt,
        theme: &ThemeTokens,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let target = if p.title.is_empty() {
            zn_ui_theme::tr(zn_i18n::MsgId::ChromeAddSelectedItemFallback).to_string()
        } else {
            format!("\u{201c}{}\u{201d}", p.title)
        };
        let hover_border = with_alpha(theme.primary, 0.5);
        let mut pills = div().flex().flex_wrap().gap(px(6.)).w_full();
        for (idx, &(item_type, label)) in NEW_ITEM_TYPES.iter().enumerate() {
            let key = p.item_key.clone();
            pills = pills.child(
                div()
                    .id(("add-items-parent-type", idx))
                    .flex()
                    .h(px(crate::grow(theme.scale, 28.)))
                    .flex_none()
                    .items_center()
                    .gap(px(6.))
                    .rounded(px(theme.radius_md))
                    .border_1()
                    .px(px(10.))
                    .cursor_pointer()
                    .bg(theme.background)
                    .border_color(theme.border)
                    .hover(move |s| s.border_color(hover_border))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        let key = key.clone();
                        this.state
                            .update(cx, |st, cx| st.create_parent_of_type(key, item_type, cx));
                    }))
                    .child(icon(
                        item_type_icon(item_type),
                        13.,
                        theme.secondary_foreground,
                    ))
                    .child(
                        div()
                            .text_size(px(12. * theme.scale))
                            .text_color(theme.secondary_foreground)
                            .whitespace_nowrap()
                            .child(label),
                    ),
            );
        }
        let key_for_create = p.item_key.clone();
        div()
            .flex()
            .flex_col()
            .gap(px(12.))
            .w_full()
            .child(dialog_title(zn_ui_theme::tr(zn_i18n::MsgId::ItemMenuMetaCreateParent).as_ref(), theme))
            .child(dialog_description(
                zn_ui_theme::tf(
                    zn_i18n::MsgId::ChromeAddBecomesParent,
                    &[("target", zn_i18n::Arg::Text(&target))],
                ),
                theme,
            ))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(6.))
                    .child(
                        div()
                            .text_size(px(11.5 * theme.scale))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(theme.muted_foreground)
                            .child(zn_ui_theme::tr(zn_i18n::MsgId::ChromeCreateParentEnterId)),
                    )
                    .child(self.dialog_input.clone()),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(6.))
                    .child(
                        div()
                            .text_size(px(11.5 * theme.scale))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(theme.muted_foreground)
                            .child(zn_ui_theme::tr(zn_i18n::MsgId::ChromeCreateParentOrEmpty)),
                    )
                    .child(pills),
            )
            .child(
                div()
                    .mt(px(4.))
                    .flex()
                    .items_center()
                    .flex_wrap()
                    .justify_end()
                    .gap(px(8.))
                    .child(
                        button(
                            "add-items-parent-cancel",
                            zn_ui_theme::tr(zn_i18n::MsgId::CommonCancel),
                            None,
                            ButtonVariant::Outline,
                            30.,
                            theme,
                        )
                        .on_click(cx.listener(|this, _, _, cx| this.close_dialog(cx))),
                    )
                    .child(
                        button(
                            "add-items-parent-create",
                            zn_ui_theme::tr(zn_i18n::MsgId::CommonCreate),
                            None,
                            ButtonVariant::Primary,
                            30.,
                            theme,
                        )
                        .on_click(cx.listener(move |this, _, _, cx| {
                            let text = this.dialog_input.read(cx).text().trim().to_owned();
                            if text.is_empty() {
                                return;
                            }
                            let key = key_for_create.clone();
                            this.state.update(cx, |st, cx| {
                                st.create_parent_from_identifier(key, &text, cx)
                            });
                        })),
                    ),
            )
            .into_any_element()
    }

    fn render_copy_to_prompt(&self, p: &CopyToPrompt, theme: &ThemeTokens, cx: &mut Context<Self>) -> AnyElement {
        let hover = with_alpha(theme.primary, 0.08);
        let mut list = div()
            .id("copy-to-places")
            .occlude()
            .flex()
            .flex_col()
            .max_h(px(300.))
            .overflow_y_scroll()
            .rounded(px(theme.radius_lg))
            .border_1()
            .border_color(theme.border)
            .p(px(4.));
        for (idx, place) in p.places.iter().enumerate() {
            let selected = p.selected == Some(idx);
            let (picture, weight) = match place.target.library_id {
                _ if place.depth > 0 => ("folder", FontWeight::NORMAL),
                1 => ("library", FontWeight::MEDIUM),
                _ => ("users", FontWeight::MEDIUM),
            };
            let color = if selected { theme.primary_deep } else { theme.popover_foreground };
            list = list.child(
                div()
                    .id(("copy-to-place", idx))
                    .debug_selector(move || format!("copy-to-place-{idx}"))
                    .flex()
                    .flex_row_dir(theme.dir)
                    .flex_none()
                    .items_center()
                    .gap(px(8.))
                    .min_h(px(28.))
                    .ps(theme.dir, px(8. + place.depth as f32 * 16.))
                    .pe(theme.dir, px(8.))
                    .rounded(px(theme.radius_md))
                    .cursor_pointer()
                    .when(selected, |row| row.bg(theme.primary_tint))
                    .when(!selected, |row| row.hover(move |s| s.bg(hover)))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.state.update(cx, |st, cx| st.update_copy_dialog(|p| p.selected = Some(idx), cx));
                    }))
                    .child(icon(picture, 14., if selected { theme.primary } else { theme.muted_foreground }))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_size(px(13. * theme.scale))
                            .font_weight(weight)
                            .text_color(color)
                            .child(auto_bidi(&place.name)),
                    ),
            );
        }

        let option = |id: &'static str, label: MsgId, ticked: bool, toggle: fn(&mut CopyToPrompt)| {
            div()
                .id(id)
                .debug_selector(move || id.into())
                .flex()
                .flex_row_dir(theme.dir)
                .items_center()
                .gap(px(8.))
                .cursor_pointer()
                .text_size(px(13. * theme.scale))
                .text_color(theme.popover_foreground)
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.state.update(cx, |st, cx| st.update_copy_dialog(toggle, cx));
                }))
                .child(check_box(ticked, theme))
                .child(tr(label))
        };
        let notes = option("copy-to-notes", MsgId::CopyIncludeNotes, p.options.notes, |p| {
            p.options.notes = !p.options.notes;
        });
        let ai_notes = option("copy-to-ai-notes", MsgId::CopyIncludeAiNotes, p.options.agent_files, |p| {
            p.options.agent_files = !p.options.agent_files;
        });

        let cancel = button("copy-to-cancel", tr(MsgId::CommonCancel), None, ButtonVariant::Outline, 30., theme)
            .on_click(cx.listener(|this, _, _, cx| this.close_dialog(cx)));
        let copy = button("copy-to-copy", tr(MsgId::CommonCopy), None, ButtonVariant::Primary, 30., theme)
            .debug_selector(|| "copy-to-copy".into())
            .when(p.selected.is_none(), |button| button.opacity(0.5))
            .on_click(cx.listener(|this, _, _, cx| {
                this.state.update(cx, |st, cx| st.confirm_copy_dialog(cx));
            }));
        div()
            .flex()
            .flex_col()
            .gap(px(12.))
            .w_full()
            .child(dialog_title(tr(MsgId::CopyToTitle).as_ref(), theme))
            .child(dialog_description(tr(MsgId::CopyToDesc), theme))
            .child(list)
            .child(div().flex().flex_col().gap(px(8.)).child(notes).child(ai_notes))
            .child(div().mt(px(4.)).flex().items_center().justify_end().gap(px(8.)).child(cancel).child(copy))
            .into_any_element()
    }
}
