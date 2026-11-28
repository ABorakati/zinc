use gpui::{
    AppContext, Context, Entity, Focusable, FontWeight, Hsla, InteractiveElement, IntoElement,
    MouseButton, ParentElement, Render, SharedString, StatefulInteractiveElement, Styled, Window,
    div, px, rgba,
};
use zn_ui_state::{
    ActiveDialog, ActiveTab, AppState, CardDensity, MenuAction, OpenMenu, PopupMenuItem, ToastKind,
    ToastMessage, ViewMode,
};
use zn_ui_theme::{
    ButtonVariant, TextInputEvent, ThemeTokens, WhenExt, ZnTextInput, button, divider, hot_call,
    icon, item_type_icon, parse_hex_color, toggle_switch, with_alpha,
};

use crate::RemoveTagColorTarget;

/// Quiet Paper / Zotero 9-color tag swatch palette.
const TAG_PALETTE: &[(&str, &str)] = &[
    ("Red", "#FF6666"),
    ("Orange", "#FF8C19"),
    ("Gray", "#999999"),
    ("Green", "#5FB236"),
    ("Teal", "#009980"),
    ("Blue", "#2EA8E5"),
    ("Navy", "#576DD9"),
    ("Purple", "#A28AE5"),
    ("Plum", "#A6507B"),
];

const NEW_ITEM_TYPES: &[(&str, &str)] = &[
    ("journalArticle", "Journal Article"),
    ("book", "Book"),
    ("bookSection", "Book Section"),
    ("conferencePaper", "Conference Paper"),
    ("webpage", "Web Page"),
    ("preprint", "Preprint"),
    ("thesis", "Thesis"),
    ("report", "Report"),
];

pub struct OverlayHostView {
    state: Entity<AppState>,
    dialog_input: Entity<ZnTextInput>,
    last_dialog_tag: Option<String>,
    needs_input_focus: bool,
    new_item_type: String,
}

impl OverlayHostView {
    pub fn new(state: Entity<AppState>, cx: &mut Context<Self>) -> Self {
        let dialog_input = cx.new(|cx| ZnTextInput::new("", cx).with_bordered().with_font_size(13.));

        cx.observe(&state, |this, state_entity, cx| {
            let dialog = state_entity.read(cx).open_dialog.clone();
            let tag = dialog.as_ref().map(dialog_identity_tag);
            if this.last_dialog_tag != tag {
                this.last_dialog_tag = tag;
                match dialog {
                    Some(ActiveDialog::NewCollection { initial, .. }) => {
                        this.dialog_input.update(cx, |inp, cx| {
                            inp.set_placeholder("Collection name", cx);
                            inp.set_text(initial, cx);
                        });
                        this.needs_input_focus = true;
                    }
                    Some(ActiveDialog::RenameCollection { current, .. }) => {
                        this.dialog_input.update(cx, |inp, cx| {
                            inp.set_placeholder("Collection name", cx);
                            inp.set_text(current, cx);
                        });
                        this.needs_input_focus = true;
                    }
                    Some(ActiveDialog::NewItem { item_type }) => {
                        this.new_item_type = item_type;
                        this.dialog_input.update(cx, |inp, cx| {
                            inp.set_placeholder("Item title", cx);
                            inp.set_text("", cx);
                        });
                        this.needs_input_focus = true;
                    }
                    Some(ActiveDialog::AddByIdentifier) => {
                        this.dialog_input.update(cx, |inp, cx| {
                            inp.set_placeholder("DOI, ISBN, PMID, or arXiv ID", cx);
                            inp.set_text("", cx);
                        });
                        this.needs_input_focus = true;
                    }
                    _ => {
                        this.needs_input_focus = false;
                    }
                }
            }
            cx.notify();
        })
        .detach();

        cx.subscribe(
            &dialog_input,
            |this, _input, event: &TextInputEvent, cx| match event {
                TextInputEvent::Submit(_) => this.submit_active_dialog(cx),
                TextInputEvent::Cancel => this.close_dialog(cx),
                TextInputEvent::Changed(_) => {}
            },
        )
        .detach();

        Self {
            state,
            dialog_input,
            last_dialog_tag: None,
            needs_input_focus: false,
            new_item_type: "journalArticle".into(),
        }
    }

    fn close_dialog(&mut self, cx: &mut Context<Self>) {
        self.state.update(cx, |st, cx| {
            st.open_dialog = None;
            cx.notify();
        });
    }

    fn submit_active_dialog(&mut self, cx: &mut Context<Self>) {
        let dialog = self.state.read(cx).open_dialog.clone();
        let text = self.dialog_input.read(cx).text().trim().to_owned();

        match dialog {
            Some(ActiveDialog::NewCollection { parent_key, .. }) => {
                if text.is_empty() {
                    return;
                }
                self.state.update(cx, |st, cx| {
                    st.open_dialog = None;
                    st.create_new_collection(&text, parent_key.as_deref(), cx);
                });
            }
            Some(ActiveDialog::RenameCollection { key, current }) => {
                self.state.update(cx, |st, cx| {
                    st.open_dialog = None;
                    if !text.is_empty() && text != current {
                        st.rename_collection(&key, &text, cx);
                    } else {
                        cx.notify();
                    }
                });
            }
            Some(ActiveDialog::NewItem { .. }) => {
                let ty = self.new_item_type.clone();
                self.state.update(cx, |st, cx| {
                    st.open_dialog = None;
                    st.create_new_item(&ty, &text, cx);
                });
            }
            Some(ActiveDialog::AddByIdentifier) => {
                if text.is_empty() {
                    return;
                }
                let (item_type, title) = parse_identifier_seed(&text);
                self.state.update(cx, |st, cx| {
                    st.open_dialog = None;
                    st.create_new_item(item_type, &title, cx);
                });
            }
            _ => {}
        }
    }

    fn execute_menu_item(&mut self, label: String, action: MenuAction, cx: &mut Context<Self>) {
        if matches!(action, MenuAction::Noop) {
            match label.as_str() {
                "Remove colour" => {
                    let target = cx
                        .try_global::<RemoveTagColorTarget>()
                        .and_then(|g| g.0.clone());
                    self.state.update(cx, |st, cx| {
                        st.open_menu = None;
                        if let Some(tag) = target {
                            st.set_tag_color(&tag, None, cx);
                        } else {
                            cx.notify();
                        }
                    });
                    return;
                }
                "Library" => {
                    self.state.update(cx, |st, cx| {
                        st.open_menu = None;
                        st.active_tab = ActiveTab::Library;
                        cx.notify();
                    });
                    return;
                }
                "List view" => {
                    self.state.update(cx, |st, cx| {
                        st.open_menu = None;
                        st.set_view_mode(ViewMode::Cards, cx);
                    });
                    return;
                }
                "Classic table" => {
                    self.state.update(cx, |st, cx| {
                        st.open_menu = None;
                        st.set_view_mode(ViewMode::Table, cx);
                    });
                    return;
                }
                _ => {}
            }
        }

        self.state.update(cx, |st, cx| {
            st.run_menu_action(action, cx);
        });
    }

    fn render_inner(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        if self.needs_input_focus {
            self.needs_input_focus = false;
            let fh = self.dialog_input.read(cx).focus_handle(cx);
            window.focus(&fh);
        }

        let theme = cx.global::<ThemeTokens>().clone();

        let (open_menu, open_dialog, toasts) = {
            let st = self.state.read(cx);
            (
                st.open_menu.clone(),
                st.open_dialog.clone(),
                st.toasts.clone(),
            )
        };

        if open_menu.is_none() && open_dialog.is_none() && toasts.is_empty() {
            return div();
        }

        let mut root = div()
            .absolute()
            .inset_0()
            .font_family(theme.font_sans.clone());

        if let Some(menu) = open_menu {
            root = root.child(self.render_popup_menu(&menu, &theme, window, cx));
        }

        if let Some(dialog) = open_dialog {
            root = root.child(self.render_dialog(&dialog, &theme, cx));
        }

        if !toasts.is_empty() {
            root = root.child(self.render_toasts(&toasts, &theme, cx));
        }

        root
    }

    fn render_popup_menu(
        &self,
        menu: &OpenMenu,
        theme: &ThemeTokens,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let vp = window.viewport_size();
        let menu_w = menu.width.max(160.0);
        let est_h: f32 = 10.0
            + menu
                .items
                .iter()
                .map(|it| match it {
                    PopupMenuItem::Separator => 9.0,
                    PopupMenuItem::Heading(_) => 26.0,
                    PopupMenuItem::Action { .. } => 30.0,
                })
                .sum::<f32>();

        let max_x = (f32::from(vp.width) - menu_w - 8.0).max(8.0);
        let max_y = (f32::from(vp.height) - est_h.min(480.0) - 8.0).max(8.0);
        let left = f32::from(menu.position.x).clamp(8.0, max_x);
        let top = f32::from(menu.position.y).clamp(8.0, max_y);

        let has_lead = menu.items.iter().any(|it| match it {
            PopupMenuItem::Action { icon, checked, .. } => icon.is_some() || *checked,
            _ => false,
        });

        let mut panel = div()
            .id("overlay-menu-panel")
            .occlude()
            .absolute()
            .left(px(left))
            .top(px(top))
            .w(px(menu_w))
            .max_h(px(480.))
            .overflow_y_scroll()
            .flex()
            .flex_col()
            .rounded(px(8.))
            .border_1()
            .border_color(theme.border)
            .bg(theme.popover)
            .p(px(4.))
            .shadow(theme.raised_shadow());

        let accent = theme.accent;
        let destructive = theme.destructive;

        for (idx, item) in menu.items.iter().enumerate() {
            match item {
                PopupMenuItem::Separator => {
                    panel = panel.child(
                        div()
                            .my(px(4.))
                            .h(px(1.))
                            .w_full()
                            .flex_none()
                            .bg(theme.border),
                    );
                }
                PopupMenuItem::Heading(text) => {
                    panel = panel.child(
                        div().flex().flex_none().px(px(8.)).py(px(4.)).child(
                            div()
                                .text_size(px(11. * theme.scale))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(theme.muted_foreground)
                                .child(text.clone()),
                        ),
                    );
                }
                PopupMenuItem::Action {
                    label,
                    icon: icon_name,
                    shortcut,
                    checked,
                    danger,
                    disabled,
                    action,
                } => {
                    let fg = if *danger {
                        theme.destructive
                    } else {
                        theme.popover_foreground
                    };
                    let hover_bg = if *danger {
                        with_alpha(destructive, 0.12)
                    } else {
                        accent
                    };

                    let mut row = div()
                        .id(("overlay-menu-item", idx))
                        .flex()
                        .flex_none()
                        .w_full()
                        .items_center()
                        .gap(px(8.))
                        .rounded(px(5.))
                        .px(px(8.))
                        .py(px(6.))
                        .when(!*disabled, |d| {
                            d.cursor_pointer().hover(move |s| s.bg(hover_bg))
                        })
                        .when(*disabled, |d| d.opacity(0.45));

                    if !*disabled {
                        let act = action.clone();
                        let lbl = label.clone();
                        row = row.on_click(cx.listener(move |this, _, _, cx| {
                            this.execute_menu_item(lbl.clone(), act.clone(), cx);
                        }));
                    }

                    if has_lead {
                        let mut lead = div()
                            .flex()
                            .size(px(14.))
                            .flex_none()
                            .items_center()
                            .justify_center();
                        if *checked {
                            lead = lead.child(icon("check", 14., fg));
                        } else if let Some(ic) = icon_name {
                            let ic_color = if *danger {
                                theme.destructive
                            } else {
                                theme.muted_foreground
                            };
                            lead = lead.child(icon(ic, 14., ic_color));
                        }
                        row = row.child(lead);
                    }

                    row = row.child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .text_ellipsis()
                            .text_size(px(13. * theme.scale))
                            .text_color(fg)
                            .child(label.clone()),
                    );

                    if let Some(sc) = shortcut {
                        row = row.child(
                            div()
                                .ml(px(16.))
                                .flex_none()
                                .text_size(px(11.5 * theme.scale))
                                .text_color(with_alpha(fg, 0.6))
                                .whitespace_nowrap()
                                .child(sc.clone()),
                        );
                    }

                    panel = panel.child(row);
                }
            }
        }

        div()
            .absolute()
            .inset_0()
            .child(
                div()
                    .id("overlay-menu-backdrop")
                    .absolute()
                    .inset_0()
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, _, _, cx| {
                            this.state.update(cx, |st, cx| st.close_menu(cx));
                        }),
                    )
                    .on_mouse_down(
                        MouseButton::Right,
                        cx.listener(|this, _, _, cx| {
                            this.state.update(cx, |st, cx| st.close_menu(cx));
                        }),
                    ),
            )
            .child(panel)
    }

    fn render_dialog(
        &self,
        dialog: &ActiveDialog,
        theme: &ThemeTokens,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let card_w = match dialog {
            ActiveDialog::TagColorPicker { .. } => 340.,
            ActiveDialog::NewItem { .. } => 440.,
            ActiveDialog::CustomizeCards => 380.,
            _ => 400.,
        };

        let card_body = match dialog {
            ActiveDialog::NewCollection { parent_key, .. } => {
                let title = if parent_key.is_some() {
                    "New Subcollection"
                } else {
                    "New Collection"
                };
                self.render_input_dialog(
                    title,
                    Some("Enter a name for the new collection."),
                    "Create",
                    theme,
                    cx,
                )
                .into_any_element()
            }
            ActiveDialog::RenameCollection { .. } => self
                .render_input_dialog("Rename Collection", None, "Rename", theme, cx)
                .into_any_element(),
            ActiveDialog::NewItem { .. } => {
                self.render_new_item_dialog(theme, cx).into_any_element()
            }
            ActiveDialog::AddByIdentifier => self
                .render_input_dialog(
                    "Add Item by Identifier",
                    Some("Enter a DOI, ISBN, PMID, or arXiv ID to add a reference."),
                    "Add Item",
                    theme,
                    cx,
                )
                .into_any_element(),
            ActiveDialog::TagColorPicker { tag } => self
                .render_tag_color_picker(tag, theme, cx)
                .into_any_element(),
            ActiveDialog::ConfirmEmptyTrash { count } => {
                let n = *count;
                let body = format!(
                    "{n} {} will be deleted permanently. This cannot be undone.",
                    if n == 1 { "item" } else { "items" }
                );
                self.render_confirm_dialog(
                    "Empty Trash?",
                    body,
                    "Empty Trash",
                    theme,
                    cx.listener(|this, _, _, cx| {
                        this.state.update(cx, |st, cx| {
                            st.open_dialog = None;
                            st.empty_trash(cx);
                        });
                    }),
                    cx,
                )
                .into_any_element()
            }
            ActiveDialog::ConfirmDeleteCollection { key, name } => {
                let key = key.clone();
                self.render_confirm_dialog(
                    &format!("Delete collection \"{name}\"?"),
                    "The items inside are kept in your library; only the collection is removed."
                        .into(),
                    "Delete",
                    theme,
                    cx.listener(move |this, _, _, cx| {
                        let k = key.clone();
                        this.state.update(cx, |st, cx| {
                            st.open_dialog = None;
                            st.delete_collection(&k, cx);
                        });
                    }),
                    cx,
                )
                .into_any_element()
            }
            ActiveDialog::ConfirmDeleteTag { tag } => {
                let tag_name = tag.clone();
                self.render_confirm_dialog(
                    &format!("Delete tag \"{tag}\"?"),
                    "The tag will be removed from all matching items in your library.".into(),
                    "Delete Tag",
                    theme,
                    cx.listener(move |this, _, _, cx| {
                        let t = tag_name.clone();
                        this.state.update(cx, |st, cx| {
                            st.open_dialog = None;
                            let matching_keys: Vec<String> = st
                                .items
                                .iter()
                                .filter(|it| {
                                    it.tags
                                        .as_ref()
                                        .is_some_and(|ts| ts.iter().any(|x| x.tag == t))
                                })
                                .map(|it| it.key.clone())
                                .collect();
                            for k in matching_keys {
                                st.remove_tag_from_item(&k, &t, cx);
                            }
                            st.tag_filter.retain(|x| x != &t);
                            st.set_tag_color(&t, None, cx);
                            st.reload_all_sync();
                            st.toast(
                                format!("Deleted tag \"{t}\""),
                                None,
                                ToastKind::Success,
                                cx,
                            );
                        });
                    }),
                    cx,
                )
                .into_any_element()
            }
            ActiveDialog::CustomizeCards => {
                self.render_customize_cards_dialog(theme, cx).into_any_element()
            }
        };

        div()
            .absolute()
            .inset_0()
            .flex()
            .items_center()
            .justify_center()
            // Dimmed click-away backdrop
            .child(
                div()
                    .id("overlay-dialog-backdrop")
                    .absolute()
                    .inset_0()
                    .bg(rgba(0x00000044))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, _, _, cx| {
                            this.close_dialog(cx);
                        }),
                    ),
            )
            // Centered modal card
            .child(
                div()
                    .id("overlay-dialog-card")
                    .occlude()
                    .relative()
                    .flex()
                    .flex_col()
                    .w(px(card_w))
                    .max_w(px(460.))
                    .rounded(px(12.))
                    .border_1()
                    .border_color(theme.border)
                    .bg(theme.popover)
                    .p(px(20.))
                    .shadow(theme.raised_shadow())
                    .child(card_body),
            )
    }

    fn render_input_dialog(
        &self,
        title: &str,
        description: Option<&str>,
        confirm_label: &str,
        theme: &ThemeTokens,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let mut col = div().flex().flex_col().gap(px(12.)).w_full();

        col = col.child(dialog_title(title, theme));
        if let Some(desc) = description {
            col = col.child(dialog_description(desc, theme));
        }

        col = col.child(self.dialog_input.clone()).child(
            div()
                .mt(px(4.))
                .flex()
                .items_center()
                .justify_end()
                .gap(px(8.))
                .child(
                    button(
                        "dialog-cancel-btn",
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
                        "dialog-confirm-btn",
                        confirm_label.to_owned(),
                        None,
                        ButtonVariant::Primary,
                        30.,
                        theme,
                    )
                    .on_click(cx.listener(|this, _, _, cx| this.submit_active_dialog(cx))),
                ),
        );

        col
    }

    fn render_new_item_dialog(
        &self,
        theme: &ThemeTokens,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let hover_border = with_alpha(theme.primary, 0.5);
        let mut pills = div().flex().flex_wrap().gap(px(6.)).w_full();

        for (idx, &(ty, label)) in NEW_ITEM_TYPES.iter().enumerate() {
            let active = self.new_item_type == ty;
            let fg = if active {
                theme.primary_deep
            } else {
                theme.secondary_foreground
            };

            pills = pills.child(
                div()
                    .id(("new-item-type", idx))
                    .flex()
                    .h(px(28.))
                    .flex_none()
                    .items_center()
                    .gap(px(6.))
                    .rounded(px(7.))
                    .border_1()
                    .px(px(10.))
                    .cursor_pointer()
                    .when(active, |d| {
                        d.bg(theme.primary_tint).border_color(theme.primary_line)
                    })
                    .when(!active, |d| {
                        d.bg(theme.background)
                            .border_color(theme.border)
                            .hover(move |s| s.border_color(hover_border))
                    })
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.new_item_type = ty.to_owned();
                        cx.notify();
                    }))
                    .child(icon(item_type_icon(ty), 13., fg))
                    .child(
                        div()
                            .text_size(px(12. * theme.scale))
                            .font_weight(if active {
                                FontWeight::MEDIUM
                            } else {
                                FontWeight::NORMAL
                            })
                            .text_color(fg)
                            .whitespace_nowrap()
                            .child(label),
                    ),
            );
        }

        div()
            .flex()
            .flex_col()
            .gap(px(12.))
            .w_full()
            .child(dialog_title("New Item", theme))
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
                            .child("Item Type"),
                    )
                    .child(pills),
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
                            .child("Title"),
                    )
                    .child(self.dialog_input.clone()),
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
                            "dialog-new-item-cancel",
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
                            "dialog-new-item-create",
                            "Create Item",
                            None,
                            ButtonVariant::Primary,
                            30.,
                            theme,
                        )
                        .on_click(cx.listener(|this, _, _, cx| this.submit_active_dialog(cx))),
                    ),
            )
    }

    fn render_tag_color_picker(
        &self,
        tag: &str,
        theme: &ThemeTokens,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let current_color = self
            .state
            .read(cx)
            .tag_colors
            .get(tag)
            .map(|c| c.color.to_ascii_lowercase());
        let has_current = current_color.is_some();
        let accent = theme.accent;

        let mut grid = div().flex().flex_wrap().gap(px(8.)).w_full();
        for (idx, &(name, hex)) in TAG_PALETTE.iter().enumerate() {
            let selected = current_color.as_deref() == Some(&hex.to_ascii_lowercase());
            let swatch_color = parse_hex_color(hex).unwrap_or(theme.primary);
            let tag_clone = tag.to_owned();

            grid = grid.child(
                div()
                    .id(("tag-swatch", idx))
                    .flex()
                    .w(px(92.))
                    .flex_col()
                    .items_center()
                    .gap(px(4.))
                    .rounded(px(8.))
                    .border_1()
                    .py(px(8.))
                    .cursor_pointer()
                    .when(selected, |d| d.border_color(theme.primary).bg(theme.primary_soft))
                    .when(!selected, |d| {
                        d.border_color(Hsla::transparent_black())
                            .hover(move |s| s.bg(accent))
                    })
                    .on_click(cx.listener(move |this, _, _, cx| {
                        let t = tag_clone.clone();
                        this.state.update(cx, |st, cx| {
                            st.open_dialog = None;
                            st.set_tag_color(&t, Some(hex), cx);
                        });
                    }))
                    .child(div().size(px(22.)).rounded_full().bg(swatch_color))
                    .child(
                        div()
                            .text_size(px(12. * theme.scale))
                            .text_color(theme.secondary_foreground)
                            .child(name),
                    ),
            );
        }

        let tag_for_remove = tag.to_owned();
        let mut footer = div()
            .mt(px(4.))
            .flex()
            .items_center()
            .justify_end()
            .gap(px(8.));

        if has_current {
            footer = footer.child(
                button(
                    "dialog-tag-color-remove",
                    "Remove colour",
                    None,
                    ButtonVariant::Outline,
                    30.,
                    theme,
                )
                .on_click(cx.listener(move |this, _, _, cx| {
                    let t = tag_for_remove.clone();
                    this.state.update(cx, |st, cx| {
                        st.open_dialog = None;
                        st.set_tag_color(&t, None, cx);
                    });
                })),
            );
        }

        footer = footer.child(
            button(
                "dialog-tag-color-cancel",
                "Cancel",
                None,
                ButtonVariant::Outline,
                30.,
                theme,
            )
            .on_click(cx.listener(|this, _, _, cx| this.close_dialog(cx))),
        );

        div()
            .flex()
            .flex_col()
            .gap(px(12.))
            .w_full()
            .child(dialog_title(&format!("Colour for \"{tag}\""), theme))
            .child(grid)
            .child(footer)
    }

    fn render_confirm_dialog(
        &self,
        title: &str,
        body: String,
        confirm_label: &str,
        theme: &ThemeTokens,
        on_confirm: impl Fn(&gpui::ClickEvent, &mut Window, &mut gpui::App) + 'static,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        div()
            .flex()
            .flex_col()
            .gap(px(12.))
            .w_full()
            .child(dialog_title(title, theme))
            .child(dialog_description(&body, theme))
            .child(
                div()
                    .mt(px(4.))
                    .flex()
                    .items_center()
                    .justify_end()
                    .gap(px(8.))
                    .child(
                        button(
                            "dialog-confirm-cancel",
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
                            "dialog-confirm-danger",
                            confirm_label.to_owned(),
                            None,
                            ButtonVariant::Danger,
                            30.,
                            theme,
                        )
                        .on_click(on_confirm),
                    ),
            )
    }

    fn render_customize_cards_dialog(
        &self,
        theme: &ThemeTokens,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let (density, show_tags, show_star, show_icons, show_unread) = {
            let st = self.state.read(cx);
            (
                st.card_density,
                st.show_card_tags,
                st.show_card_star,
                st.show_card_icons,
                st.show_unread_dots,
            )
        };

        let hover_bg = with_alpha(theme.foreground, 0.05);

        let density_row = div()
            .flex()
            .items_center()
            .justify_between()
            .gap(px(12.))
            .child(
                div()
                    .text_size(px(13. * theme.scale))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(theme.popover_foreground)
                    .child("Card density"),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(2.))
                    .rounded(px(8.))
                    .bg(theme.muted)
                    .p(px(2.))
                    .child(
                        div()
                            .id("density-comfortable")
                            .flex()
                            .h(px(26.))
                            .items_center()
                            .rounded(px(6.))
                            .px(px(10.))
                            .cursor_pointer()
                            .when(density == CardDensity::Comfortable, |d| {
                                d.bg(theme.background).shadow(theme.sm_shadow())
                            })
                            .when(density != CardDensity::Comfortable, |d| {
                                d.hover(move |s| s.bg(hover_bg))
                            })
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.state.update(cx, |st, cx| {
                                    st.card_density = CardDensity::Comfortable;
                                    st.save_prefs_now();
                                    cx.notify();
                                });
                            }))
                            .child(
                                div()
                                    .text_size(px(12. * theme.scale))
                                    .font_weight(if density == CardDensity::Comfortable {
                                        FontWeight::MEDIUM
                                    } else {
                                        FontWeight::NORMAL
                                    })
                                    .text_color(theme.foreground)
                                    .child("Comfortable"),
                            ),
                    )
                    .child(
                        div()
                            .id("density-compact")
                            .flex()
                            .h(px(26.))
                            .items_center()
                            .rounded(px(6.))
                            .px(px(10.))
                            .cursor_pointer()
                            .when(density == CardDensity::Compact, |d| {
                                d.bg(theme.background).shadow(theme.sm_shadow())
                            })
                            .when(density != CardDensity::Compact, |d| {
                                d.hover(move |s| s.bg(hover_bg))
                            })
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.state.update(cx, |st, cx| {
                                    st.card_density = CardDensity::Compact;
                                    st.save_prefs_now();
                                    cx.notify();
                                });
                            }))
                            .child(
                                div()
                                    .text_size(px(12. * theme.scale))
                                    .font_weight(if density == CardDensity::Compact {
                                        FontWeight::MEDIUM
                                    } else {
                                        FontWeight::NORMAL
                                    })
                                    .text_color(theme.foreground)
                                    .child("Compact"),
                            ),
                    ),
            );

        div()
            .flex()
            .flex_col()
            .gap(px(12.))
            .w_full()
            .child(dialog_title("Customize Cards", theme))
            .child(density_row)
            .child(divider(theme))
            .child(customize_toggle_row(
                "card-opt-tags",
                "Show tags",
                show_tags,
                theme,
                cx.listener(|this, _, _, cx| {
                    this.state.update(cx, |st, cx| {
                        st.show_card_tags = !st.show_card_tags;
                        cx.notify();
                    });
                }),
            ))
            .child(customize_toggle_row(
                "card-opt-star",
                "Show star button",
                show_star,
                theme,
                cx.listener(|this, _, _, cx| {
                    this.state.update(cx, |st, cx| {
                        st.show_card_star = !st.show_card_star;
                        cx.notify();
                    });
                }),
            ))
            .child(customize_toggle_row(
                "card-opt-icons",
                "Show item type icons",
                show_icons,
                theme,
                cx.listener(|this, _, _, cx| {
                    this.state.update(cx, |st, cx| {
                        st.show_card_icons = !st.show_card_icons;
                        cx.notify();
                    });
                }),
            ))
            .child(customize_toggle_row(
                "card-opt-unread",
                "Show unread dots",
                show_unread,
                theme,
                cx.listener(|this, _, _, cx| {
                    this.state.update(cx, |st, cx| {
                        st.show_unread_dots = !st.show_unread_dots;
                        st.save_prefs_now();
                        cx.notify();
                    });
                }),
            ))
            .child(
                div()
                    .mt(px(4.))
                    .flex()
                    .justify_end()
                    .child(
                        button(
                            "dialog-customize-done",
                            "Done",
                            None,
                            ButtonVariant::Primary,
                            30.,
                            theme,
                        )
                        .on_click(cx.listener(|this, _, _, cx| this.close_dialog(cx))),
                    ),
            )
    }

    fn render_toasts(
        &self,
        toasts: &[ToastMessage],
        theme: &ThemeTokens,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let mut stack = div()
            .absolute()
            .bottom(px(16.))
            .right(px(16.))
            .flex()
            .flex_col()
            .gap(px(8.))
            .max_w(px(360.));

        for toast in toasts {
            let (ic_name, ic_color, border_color): (&'static str, Hsla, Hsla) = match toast.kind {
                ToastKind::Info => ("info", theme.primary, theme.border),
                ToastKind::Success => ("circle-check", theme.success_foreground, theme.border),
                ToastKind::Error => (
                    "circle-alert",
                    theme.destructive,
                    with_alpha(theme.destructive, 0.45),
                ),
            };
            let toast_id = toast.id;

            let mut text_col = div().flex().flex_col().flex_1().min_w_0().gap(px(2.)).child(
                div()
                    .text_size(px(13. * theme.scale))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(theme.popover_foreground)
                    .child(toast.title.clone()),
            );

            if let Some(ref desc) = toast.description {
                text_col = text_col.child(
                    div()
                        .text_size(px(12. * theme.scale))
                        .text_color(theme.muted_foreground)
                        .child(desc.clone()),
                );
            }

            stack = stack.child(
                div()
                    .id(("overlay-toast", toast_id as usize))
                    .occlude()
                    .flex()
                    .min_w(px(240.))
                    .items_start()
                    .gap(px(10.))
                    .rounded(px(10.))
                    .border_1()
                    .border_color(border_color)
                    .bg(theme.popover)
                    .px(px(14.))
                    .py(px(10.))
                    .shadow(theme.raised_shadow())
                    .cursor_pointer()
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.state.update(cx, |st, cx| {
                            st.dismiss_toast(toast_id, cx);
                        });
                    }))
                    .child(div().mt(px(1.)).flex_none().child(icon(ic_name, 16., ic_color)))
                    .child(text_col)
                    .child(
                        div()
                            .mt(px(2.))
                            .flex_none()
                            .child(icon("x", 12., theme.muted_foreground)),
                    ),
            );
        }

        stack
    }
}

impl Render for OverlayHostView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        hot_call(|| self.render_inner(window, cx))
    }
}

fn dialog_title(title: &str, theme: &ThemeTokens) -> impl IntoElement {
    div()
        .text_size(px(15. * theme.scale))
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(theme.popover_foreground)
        .child(SharedString::from(title.to_owned()))
}

fn dialog_description(desc: &str, theme: &ThemeTokens) -> impl IntoElement {
    div()
        .text_size(px(13. * theme.scale))
        .text_color(theme.muted_foreground)
        .child(SharedString::from(desc.to_owned()))
}

fn customize_toggle_row(
    id: &'static str,
    label: &'static str,
    checked: bool,
    theme: &ThemeTokens,
    on_toggle: impl Fn(&gpui::ClickEvent, &mut Window, &mut gpui::App) + 'static,
) -> impl IntoElement {
    div()
        .flex()
        .items_center()
        .justify_between()
        .gap(px(12.))
        .child(
            div()
                .text_size(px(13. * theme.scale))
                .text_color(theme.popover_foreground)
                .child(label),
        )
        .child(toggle_switch(id, checked, theme).on_click(on_toggle))
}

fn dialog_identity_tag(dialog: &ActiveDialog) -> String {
    match dialog {
        ActiveDialog::NewCollection { parent_key, .. } => format!("new-col:{parent_key:?}"),
        ActiveDialog::RenameCollection { key, .. } => format!("rename-col:{key}"),
        ActiveDialog::NewItem { item_type } => format!("new-item:{item_type}"),
        ActiveDialog::AddByIdentifier => "add-id".into(),
        ActiveDialog::TagColorPicker { tag } => format!("tag-color:{tag}"),
        ActiveDialog::ConfirmEmptyTrash { count } => format!("empty-trash:{count}"),
        ActiveDialog::ConfirmDeleteCollection { key, .. } => format!("del-col:{key}"),
        ActiveDialog::ConfirmDeleteTag { tag } => format!("del-tag:{tag}"),
        ActiveDialog::CustomizeCards => "customize-cards".into(),
    }
}

fn parse_identifier_seed(raw: &str) -> (&'static str, String) {
    let trimmed = raw.trim();
    let stripped: String = trimmed
        .chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .collect();
    let is_isbn = (stripped.len() == 10 || stripped.len() == 13)
        && stripped
            .chars()
            .all(|c| c.is_ascii_digit() || c == 'X' || c == 'x');
    if is_isbn {
        ("book", format!("ISBN {trimmed}"))
    } else if trimmed.starts_with("10.") || trimmed.to_ascii_lowercase().contains("doi.org/") {
        ("journalArticle", format!("DOI {trimmed}"))
    } else if trimmed.to_ascii_lowercase().starts_with("arxiv:") {
        ("preprint", trimmed.to_owned())
    } else {
        ("journalArticle", trimmed.to_owned())
    }
}
