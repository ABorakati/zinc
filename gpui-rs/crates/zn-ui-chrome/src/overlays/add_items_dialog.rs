//! The questions that come up while items are added (`gpui-ui/src/features/additems`): an item that is
//! already in the library, which of several found items to add, and the parent of a standalone
//! attachment or note. Each one only asks; the work happens in `zn_ui_state` once the user answers.

use gpui::prelude::*;
use gpui::{
    div, px, AnyElement, Context, Div, FontWeight, InteractiveElement, IntoElement, ParentElement,
    SharedString, Styled,
};
use zn_ui_state::{
    AddItemsDialog, AddItemsPrompt, AppState, ChoosePrompt, CopyDifference, CopyExistsPrompt, CopyOptions, CopySide, CopyToPrompt,
    CreateParentPrompt, DuplicateChoice, DuplicatePrompt, Keep, PartKind,
};
use zn_i18n::{Arg, MsgId};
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

/// The boxes for notes and AI notes, each only when the items have some.
fn copy_options(
    offered: CopyOptions,
    options: CopyOptions,
    theme: &ThemeTokens,
    cx: &mut Context<OverlayHostView>,
    update: fn(&mut AppState, fn(&mut CopyOptions), &mut Context<AppState>),
) -> Option<Div> {
    let option = |id: &'static str, label: MsgId, ticked: bool, toggle: fn(&mut CopyOptions)| {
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
            .on_click(cx.listener(move |this, _, _, cx| this.state.update(cx, |st, cx| update(st, toggle, cx))))
            .child(check_box(ticked, theme))
            .child(tr(label))
    };
    let notes = offered.notes.then(|| option("copy-to-notes", MsgId::CopyIncludeNotes, options.notes, |o| o.notes = !o.notes));
    let agent_files = offered.agent_files.then(|| {
        option("copy-to-ai-notes", MsgId::CopyIncludeAiNotes, options.agent_files, |o| o.agent_files = !o.agent_files)
    });
    (offered != CopyOptions::default()).then(|| div().flex().flex_col().gap(px(8.)).children(notes).children(agent_files))
}

impl OverlayHostView {
    pub(crate) fn render_add_items_dialog(
        &mut self,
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
            AddItemsPrompt::CopyExists(p) if p.differences.is_empty() => self.render_copy_exists_prompt(p, theme, cx),
            AddItemsPrompt::CopyExists(p) => self.render_copy_differences(p, theme, cx),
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

        let options = copy_options(p.offered, p.options, theme, cx, |st, change, cx| {
            st.update_copy_dialog(|p| change(&mut p.options), cx);
        });

        let cancel = button("copy-to-cancel", tr(MsgId::CommonCancel), None, ButtonVariant::Outline, 30., theme)
            .debug_selector(|| "copy-to-cancel".into())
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
            .children(options)
            .child(div().mt(px(4.)).flex().items_center().justify_end().gap(px(8.)).child(cancel).child(copy))
            .into_any_element()
    }

    fn render_copy_exists_prompt(&self, p: &CopyExistsPrompt, theme: &ThemeTokens, cx: &mut Context<Self>) -> AnyElement {
        let title = zn_ui_theme::tr_plural(
            MsgId::CopyExistsTitle,
            p.keys.len() as u64,
            &[("count", Arg::Int(p.keys.len() as i64)), ("library", Arg::Text(&p.library))],
        );
        let options = copy_options(p.offered, p.options, theme, cx, |st, change, cx| {
            st.update_copy_exists_dialog(|p| change(&mut p.options), cx);
        });
        let overwrite = button("copy-exists-overwrite", tr(MsgId::CopyOverwrite), None, ButtonVariant::Danger, 30., theme)
            .debug_selector(|| "copy-exists-overwrite".into())
            .on_click(cx.listener(|this, _, _, cx| this.state.update(cx, |st, cx| st.answer_copy_exists(true, cx))));
        div()
            .flex()
            .flex_col()
            .gap(px(12.))
            .w_full()
            .child(dialog_title(title.as_ref(), theme))
            .child(dialog_description(tr(MsgId::CopyExistsDesc), theme))
            .children(options)
            .child(self.copy_exists_buttons(theme, cx, Some(overwrite.into_any_element())))
            .into_any_element()
    }

    fn copy_exists_buttons(&self, theme: &ThemeTokens, cx: &mut Context<Self>, overwrite: Option<AnyElement>) -> Div {
        let cancel = button("copy-exists-cancel", tr(MsgId::CommonCancel), None, ButtonVariant::Outline, 30., theme)
            .debug_selector(|| "copy-exists-cancel".into())
            .on_click(cx.listener(|this, _, _, cx| this.close_dialog(cx)));
        let merge = button("copy-exists-merge", tr(MsgId::CopyMerge), None, ButtonVariant::Primary, 30., theme)
            .debug_selector(|| "copy-exists-merge".into())
            .on_click(cx.listener(|this, _, _, cx| this.state.update(cx, |st, cx| st.answer_copy_exists(false, cx))));
        div().mt(px(4.)).flex().items_center().justify_end().gap(px(8.)).child(cancel).children(overwrite).child(merge)
    }

    /// The bar at the bottom while the user looks at an entry of the panel.
    pub(super) fn render_waiting_copy_panel(&self, count: usize, theme: &ThemeTokens, cx: &mut Context<Self>) -> AnyElement {
        let text = zn_ui_theme::tr_plural(MsgId::CopyWaiting, count as u64, &[("count", Arg::Int(count as i64))]);
        let close = button("copy-waiting-cancel", tr(MsgId::CommonCancel), None, ButtonVariant::Ghost, 28., theme)
            .debug_selector(|| "copy-waiting-cancel".into())
            .on_click(cx.listener(|this, _, _, cx| this.state.update(cx, |st, cx| st.leave_copy_panel(false, cx))));
        let reopen = button("copy-waiting-continue", tr(MsgId::CopyBackToMerge), None, ButtonVariant::Primary, 28., theme)
            .debug_selector(|| "copy-waiting-continue".into())
            .on_click(cx.listener(|this, _, _, cx| this.state.update(cx, |st, cx| st.leave_copy_panel(true, cx))));
        let bar = div()
            .id("copy-waiting")
            .occlude()
            .flex()
            .flex_row_dir(theme.dir)
            .items_center()
            .gap(px(8.))
            .ps(theme.dir, px(14.))
            .pe(theme.dir, px(8.))
            .py(px(8.))
            .rounded(px(theme.radius_lg))
            .border_1()
            .border_color(theme.primary_line)
            .bg(theme.popover)
            .shadow_lg()
            .text_size(px(13. * theme.scale))
            .text_color(theme.popover_foreground)
            .child(icon("git-merge", 14., theme.primary))
            .child(text)
            .child(close)
            .child(reopen);
        // Above the status bar.
        div().absolute().bottom(px(theme.fixed_height(40.))).left_0().right_0().flex().justify_center().child(bar).into_any_element()
    }

    fn render_copy_differences(&mut self, p: &CopyExistsPrompt, theme: &ThemeTokens, cx: &mut Context<Self>) -> AnyElement {
        let base = div().id("copy-differences").debug_selector(|| "copy-differences".into()).occlude();
        let count = p.differences.len();
        let starts = |rows: &[CopyDifference], index: usize| index == 0 || rows[index - 1].item != rows[index].item;
        // A long list draws only what is in view, and needs a fixed height for that. A short one is as high as its rows.
        let list = if count > 8 {
            let first = p.differences[0].item.as_str();
            let (old_count, old_first, state) = &mut self.copy_differences;
            if (*old_count, old_first.as_str()) != (count, first) {
                state.reset(count);
                (*old_count, *old_first) = (count, first.to_owned());
            }
            let state = state.clone();
            let rows = cx.processor(move |this, index: usize, _, cx| {
                let st = this.state.read(cx);
                let Some(AddItemsPrompt::CopyExists(p)) = st.add_items_dialog().map(|dialog| &dialog.prompt) else {
                    return div().into_any_element();
                };
                let Some(difference) = p.differences.get(index).cloned() else {
                    return div().into_any_element();
                };
                let starts = starts(&p.differences, index);
                let (library, source, theme) = (p.library.clone(), p.source.clone(), cx.global::<ThemeTokens>().clone());
                this.render_copy_difference(index, &difference, starts, [&library, &source], &theme, cx)
                    .w_full()
                    .pb(px(14.))
                    .into_any_element()
            });
            base.h(px(380.)).child(gpui::list(state, rows).size_full())
        } else {
            let mut list = base.flex().flex_col().gap(px(14.)).max_h(px(380.)).overflow_y_scroll();
            for (index, difference) in p.differences.iter().enumerate() {
                let starts = starts(&p.differences, index);
                list = list.child(self.render_copy_difference(index, difference, starts, [&p.library, &p.source], theme, cx));
            }
            list
        };
        let keep_all = (count > 1).then(|| {
            let all = |name: &'static str, library: &str, keep: Keep| {
                let text = zn_i18n::tf(MsgId::CopyKeepAll, &[("library", Arg::Text(library))]);
                button(name, text, None, ButtonVariant::Outline, 26., theme)
                    .debug_selector(move || name.into())
                    .max_w_full()
                    .overflow_hidden()
                    .on_click(cx.listener(move |this, _, _, cx| this.state.update(cx, |st, cx| st.keep_all_copies(keep, cx))))
            };
            let existing = all("copy-keep-all-existing", &p.library, Keep::Existing);
            let new = all("copy-take-all-new", &p.source, Keep::New);
            div().flex().flex_row_dir(theme.dir).flex_wrap().gap(px(8.)).child(existing).child(new)
        });
        div()
            .flex()
            .flex_col()
            .gap(px(12.))
            .w_full()
            .child(dialog_title(tr(MsgId::CopyChooseTitle).as_ref(), theme))
            .child(dialog_description(tr(MsgId::CopyChooseDesc), theme))
            .children(keep_all)
            .child(list)
            .child(self.copy_exists_buttons(theme, cx, None))
            .into_any_element()
    }

    fn render_copy_difference(
        &self,
        index: usize,
        difference: &CopyDifference,
        // The first difference of its paper shows the title, when there are several papers.
        starts: bool,
        [library, source]: [&str; 2],
        theme: &ThemeTokens,
        cx: &mut Context<Self>,
    ) -> Div {
        let paper = difference.paper.as_ref().filter(|_| starts).map(|title| {
            div()
                .flex_none()
                .pb(px(8.))
                .text_size(px(13. * theme.scale))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(theme.popover_foreground)
                .child(auto_bidi(title))
        });
        let (picture, label) = match difference.kind {
            PartKind::Field => ("info", difference.label.clone().into()),
            PartKind::File => ("paperclip", difference.label.clone().into()),
            PartKind::Note => ("sticky-note", tr(MsgId::CopyDifferingNote)),
        };
        let choice = |name: &'static str, keep: Keep, heading: SharedString, side: Option<&CopySide>| {
            let chosen = difference.keep == keep;
            let hover = with_alpha(theme.primary, 0.08);
            let heading = div().text_size(px(11.5 * theme.scale)).text_color(theme.muted_foreground).child(heading);
            let text = side.map(|side| {
                div().max_h(px(60. * theme.scale)).line_height(px(20. * theme.scale)).overflow_hidden().text_size(px(12.5 * theme.scale)).child(auto_bidi(&side.text))
            });
            let show = side.map(|side| {
                let key = side.key.clone();
                button((SharedString::from(format!("{name}-show")), index), tr(MsgId::CopyShow), None, ButtonVariant::Ghost, 24., theme)
                    .debug_selector(move || format!("{name}-show-{index}"))
                    .flex_none()
                    .on_click(cx.listener(move |this, _, _, cx| {
                        cx.stop_propagation();
                        this.state.update(cx, |st, cx| st.show_copy_side(&key, cx));
                    }))
            });
            div()
                .id((name, index))
                .debug_selector(move || format!("{name}-{index}"))
                .flex()
                .flex_row_dir(theme.dir)
                .items_center()
                .gap(px(8.))
                .px(px(10.))
                .py(px(6.))
                .rounded(px(theme.radius_md))
                .border_1()
                .border_color(if chosen { theme.primary_line } else { theme.border })
                .text_color(theme.popover_foreground)
                .cursor_pointer()
                .when(chosen, |row| row.bg(theme.primary_tint))
                .when(!chosen, |row| row.hover(move |s| s.bg(hover)))
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.state.update(cx, |st, cx| st.update_copy_exists_dialog(|p| p.differences[index].keep = keep, cx));
                }))
                .child(div().flex_1().min_w_0().flex().flex_col().gap(px(2.)).child(heading).children(text))
                .when(chosen, |row| row.child(icon("check", 14., theme.primary)))
                .children(show)
        };
        let heading = |library: &str, date: &str| SharedString::from(format!("{library} · {date}"));
        let existing =
            choice("copy-keep-existing", Keep::Existing, heading(library, &difference.existing.changed), Some(&difference.existing));
        let new = choice("copy-take-new", Keep::New, heading(source, &difference.new.changed), Some(&difference.new));
        let both = (difference.kind != PartKind::Field)
            .then(|| choice("copy-keep-both", Keep::Both, tr(MsgId::CopyKeepBoth), None));
        div()
            .flex()
            .flex_col()
            .flex_none()
            .gap(px(4.))
            .children(paper)
            .child(
                div()
                    .flex()
                    .flex_row_dir(theme.dir)
                    .items_center()
                    .gap(px(6.))
                    .text_size(px(12.5 * theme.scale))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(theme.popover_foreground)
                    .child(icon(picture, 13., theme.muted_foreground))
                    .child(label),
            )
            .child(existing)
            .child(new)
            .children(both)
    }
}
