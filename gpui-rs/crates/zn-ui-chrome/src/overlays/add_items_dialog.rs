//! The questions that come up while items are added (`gpui-ui/src/features/additems`): an item that is
//! already in the library, which of several found items to add, and the parent of a standalone
//! attachment or note. Each one only asks; the work happens in `zn_ui_state` once the user answers.

use gpui::prelude::*;
use gpui::{
    div, px, AnyElement, Context, FontWeight, InteractiveElement, IntoElement, ParentElement,
    SharedString, Styled,
};
use zn_ui_state::{
    AddItemsDialog, AddItemsPrompt, ChoosePrompt, CreateParentPrompt, DuplicateChoice,
    DuplicatePrompt,
};
use zn_ui_theme::{button, icon, item_type_icon, with_alpha, ButtonVariant, ThemeTokens};

use super::{dialog_description, dialog_title, OverlayHostView, NEW_ITEM_TYPES};

fn small_text(text: String, theme: &ThemeTokens) -> impl IntoElement {
    div()
        .text_size(px(12. * theme.scale))
        .text_color(theme.muted_foreground)
        .child(SharedString::from(text))
}

fn waiting_text(waiting: usize) -> String {
    match waiting {
        1 => "1 more item is waiting after this one.".to_owned(),
        n => format!("{n} more items are waiting after this one."),
    }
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
            "An item".to_owned()
        } else {
            format!("\u{201c}{}\u{201d}", p.existing.title)
        };
        let body = format!(
            "{existing} in your library has the same {}. Open it instead of adding another copy?",
            p.existing.matched_on
        );
        let mut col = div()
            .flex()
            .flex_col()
            .gap(px(12.))
            .w_full()
            .child(dialog_title("Already in your library", theme))
            .child(dialog_description(&body, theme));
        if !p.title.is_empty() {
            col = col.child(small_text(format!("Found: {}", p.title), theme));
        }
        if waiting > 0 {
            col = col.child(small_text(waiting_text(waiting), theme));
        }
        col.child(
            div()
                .mt(px(4.))
                .flex()
                .items_center()
                .justify_end()
                .gap(px(8.))
                .child(
                    button(
                        "add-items-duplicate-skip",
                        "Skip",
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
                        "Add Anyway",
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
                        "Open Existing Item",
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
            let mut check = div()
                .flex()
                .flex_none()
                .size(px(16.))
                .items_center()
                .justify_center()
                .rounded(px(theme.radius_sm))
                .border_1();
            check = if ticked {
                check
                    .border_color(theme.primary)
                    .bg(theme.primary)
                    .child(icon("check", 11., theme.primary_foreground))
            } else {
                check.border_color(theme.border).bg(theme.background)
            };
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
                detail.push_str(&format!(
                    "Already in your library ({})",
                    existing.matched_on
                ));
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

        let summary = format!("{selected} of {total} selected",);
        let add_label = match selected {
            0 => "Add".to_owned(),
            1 => "Add 1 Item".to_owned(),
            n => format!("Add {n} Items"),
        };
        let mut col = div()
            .flex()
            .flex_col()
            .gap(px(12.))
            .w_full()
            .child(dialog_title("Choose items to add", theme))
            .child(dialog_description(
                "Several items were found. Untick the ones you do not want.",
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
                                "Select All",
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
                                "Select None",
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
                                "Cancel",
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
            "the selected item".to_owned()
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
            .child(dialog_title("Create Parent Item", theme))
            .child(dialog_description(
                &format!("The new item becomes the parent of {target}."),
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
                            .child("Enter a DOI, ISBN, PMID, PMCID or arXiv ID"),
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
                            .child("Or create an empty parent of this type"),
                    )
                    .child(pills),
            )
            .child(
                div()
                    .mt(px(4.))
                    .flex()
                    .items_center()
                    .justify_end()
                    .gap(px(8.))
                    .child(
                        button(
                            "add-items-parent-cancel",
                            "Cancel",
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
                            "Create",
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
}
