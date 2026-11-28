use gpui::{
    AppContext, Context, Entity, Focusable, FontWeight, Hsla, InteractiveElement, IntoElement,
    MouseButton, ParentElement, Render, SharedString, StatefulInteractiveElement, Styled, Window,
    div, px, rgba,
};
use zn_ui_state::{
    ActiveDialog, ActiveTab, AppState, CardDensity, MenuAction, OpenMenu, PopupMenuItem,
    SavedSearchInfo, SyncState, ToastKind, ToastMessage, ViewMode,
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

const IMPORT_FORMATS: &[(&str, &str)] = &[
    ("auto", "Auto"),
    ("bibtex", "BibTeX"),
    ("ris", "RIS"),
    ("csljson", "CSL-JSON"),
    ("sqlite", "Zotero SQLite"),
];

const EXPORT_FORMATS: &[(&str, &str, &str)] = &[
    ("bibtex", "BibTeX", "bib"),
    ("betterbibtex", "Better BibTeX", "bib"),
    ("ris", "RIS", "ris"),
    ("csljson", "CSL-JSON", "json"),
    ("csv", "CSV", "csv"),
];

const SEARCH_FIELDS: &[(&str, &str)] = &[
    ("title", "Title"),
    ("creator", "Creator"),
    ("tag", "Tag"),
    ("year", "Year"),
    ("publicationTitle", "Publication"),
];

const SEARCH_OPERATORS: &[(&str, &str)] = &[
    ("contains", "contains"),
    ("is", "is"),
    ("doesNotContain", "does not contain"),
    ("startsWith", "starts with"),
];

pub struct OverlayHostView {
    state: Entity<AppState>,
    dialog_input: Entity<ZnTextInput>,
    secondary_input: Entity<ZnTextInput>,
    tertiary_input: Entity<ZnTextInput>,
    last_dialog_tag: Option<String>,
    needs_input_focus: bool,
    new_item_type: String,
    import_format: String,
    export_format: String,
    search_match_all: bool,
    search_field: String,
    search_operator: String,
    selected_dup_group: usize,
    selected_dup_master: Option<String>,
}

impl OverlayHostView {
    pub fn new(state: Entity<AppState>, cx: &mut Context<Self>) -> Self {
        let dialog_input = cx.new(|cx| ZnTextInput::new("", cx).with_bordered().with_font_size(13.));
        let secondary_input =
            cx.new(|cx| ZnTextInput::new("", cx).with_bordered().with_font_size(13.));
        let tertiary_input =
            cx.new(|cx| ZnTextInput::new("", cx).with_bordered().with_font_size(13.));

        cx.observe(&state, |this, state_entity, cx| {
            let (dialog, dup_first_master, zotero_user, webdav_url) = {
                let st = state_entity.read(cx);
                (
                    st.open_dialog.clone(),
                    st.duplicate_groups
                        .first()
                        .and_then(|g| g.keys.first().cloned()),
                    st.service_status
                        .zotero_username
                        .clone()
                        .unwrap_or_default(),
                    st.service_status.webdav_url.clone().unwrap_or_default(),
                )
            };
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
                            inp.set_placeholder("10.1038/…, ISBN, PMID, or arXiv:2301.00001", cx);
                            inp.set_text("", cx);
                        });
                        this.needs_input_focus = true;
                    }
                    Some(ActiveDialog::ImportFile) => {
                        this.import_format = "auto".into();
                        this.dialog_input.update(cx, |inp, cx| {
                            inp.set_placeholder("Path to .bib, .ris, .json, or zotero.sqlite", cx);
                            inp.set_text("", cx);
                        });
                        this.needs_input_focus = true;
                    }
                    Some(ActiveDialog::ExportLibrary { .. }) => {
                        this.export_format = "bibtex".into();
                        this.dialog_input.update(cx, |inp, cx| {
                            inp.set_placeholder("Destination path (e.g. zinc-export.bib)", cx);
                            inp.set_text("zinc-export.bib", cx);
                        });
                        this.needs_input_focus = true;
                    }
                    Some(ActiveDialog::SavedSearchBuilder) => {
                        this.search_match_all = true;
                        this.search_field = "title".into();
                        this.search_operator = "contains".into();
                        this.dialog_input.update(cx, |inp, cx| {
                            inp.set_placeholder("Saved search name", cx);
                            inp.set_text("", cx);
                        });
                        this.secondary_input.update(cx, |inp, cx| {
                            inp.set_placeholder("Match value…", cx);
                            inp.set_text("", cx);
                        });
                        this.needs_input_focus = true;
                    }
                    Some(ActiveDialog::DuplicateMerge) => {
                        this.selected_dup_group = 0;
                        this.selected_dup_master = dup_first_master;
                        this.needs_input_focus = false;
                    }
                    Some(ActiveDialog::PluginManager) => {
                        this.needs_input_focus = false;
                    }
                    Some(ActiveDialog::ZoteroSignIn) => {
                        this.dialog_input.update(cx, |inp, cx| {
                            inp.set_placeholder("Zotero API key (from zotero.org/settings/keys)", cx);
                            inp.set_text("", cx);
                        });
                        this.secondary_input.update(cx, |inp, cx| {
                            inp.set_placeholder("Zotero username or user ID", cx);
                            inp.set_text(zotero_user, cx);
                        });
                        this.tertiary_input.update(cx, |inp, cx| {
                            inp.set_placeholder("https://webdav.example.com/zotero/ (optional)", cx);
                            inp.set_text(webdav_url, cx);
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
                TextInputEvent::Changed(_) => cx.notify(),
            },
        )
        .detach();

        cx.subscribe(
            &secondary_input,
            |this, _input, event: &TextInputEvent, cx| match event {
                TextInputEvent::Submit(_) => this.submit_active_dialog(cx),
                TextInputEvent::Cancel => this.close_dialog(cx),
                TextInputEvent::Changed(_) => cx.notify(),
            },
        )
        .detach();

        cx.subscribe(
            &tertiary_input,
            |this, _input, event: &TextInputEvent, cx| match event {
                TextInputEvent::Submit(_) => this.submit_active_dialog(cx),
                TextInputEvent::Cancel => this.close_dialog(cx),
                TextInputEvent::Changed(_) => cx.notify(),
            },
        )
        .detach();

        Self {
            state,
            dialog_input,
            secondary_input,
            tertiary_input,
            last_dialog_tag: None,
            needs_input_focus: false,
            new_item_type: "journalArticle".into(),
            import_format: "auto".into(),
            export_format: "bibtex".into(),
            search_match_all: true,
            search_field: "title".into(),
            search_operator: "contains".into(),
            selected_dup_group: 0,
            selected_dup_master: None,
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
                self.state.update(cx, |st, cx| {
                    st.open_dialog = None;
                    st.add_by_identifier_live(&text, cx);
                });
            }
            Some(ActiveDialog::ImportFile) => {
                if text.is_empty() {
                    self.state.update(cx, |st, cx| {
                        st.toast(
                            "Enter a file path to import",
                            Some("Supports BibTeX, RIS, CSL-JSON, and Zotero SQLite.".into()),
                            ToastKind::Error,
                            cx,
                        );
                    });
                    return;
                }
                let fmt = self.import_format.clone();
                self.state.update(cx, |st, cx| {
                    st.open_dialog = None;
                    st.import_from_path(&text, &fmt, cx);
                });
            }
            Some(ActiveDialog::ExportLibrary { .. }) => {
                let dest = if text.is_empty() {
                    let ext = EXPORT_FORMATS
                        .iter()
                        .find(|(id, _, _)| *id == self.export_format)
                        .map(|(_, _, e)| *e)
                        .unwrap_or("bib");
                    format!("zinc-export.{ext}")
                } else {
                    text
                };
                let fmt = self.export_format.clone();
                self.state.update(cx, |st, cx| {
                    st.open_dialog = None;
                    st.export_to_path(&dest, &fmt, cx);
                });
            }
            Some(ActiveDialog::SavedSearchBuilder) => {
                let name = if text.is_empty() {
                    "Untitled Saved Search".to_owned()
                } else {
                    text
                };
                let val = self.secondary_input.read(cx).text().trim().to_owned();
                let mode = if self.search_match_all { "all" } else { "any" };
                let field = self.search_field.clone();
                let op = self.search_operator.clone();
                self.state.update(cx, |st, cx| {
                    st.open_dialog = None;
                    let key = format!("SS{:04}", st.saved_searches.len() + 1);
                    st.saved_searches.push(SavedSearchInfo {
                        key,
                        name: name.clone(),
                    });
                    st.toast(
                        format!("Created saved search \"{name}\""),
                        Some(format!("Match {mode}: {field} {op} \"{val}\"")),
                        ToastKind::Success,
                        cx,
                    );
                });
            }
            Some(ActiveDialog::ZoteroSignIn) => {
                let api_key = text;
                let username = self.secondary_input.read(cx).text().trim().to_owned();
                let webdav = self.tertiary_input.read(cx).text().trim().to_owned();
                if api_key.is_empty() && username.is_empty() {
                    self.state.update(cx, |st, cx| {
                        st.toast(
                            "Enter a Zotero API key or username",
                            None,
                            ToastKind::Error,
                            cx,
                        );
                    });
                    return;
                }
                self.state.update(cx, |st, cx| {
                    st.open_dialog = None;
                    if !username.is_empty() {
                        st.service_status.zotero_username = Some(username.clone());
                    } else {
                        st.service_status.zotero_username = Some("Zotero API".into());
                    }
                    st.service_status.webdav_url = if webdav.is_empty() {
                        None
                    } else {
                        Some(webdav.clone())
                    };
                    st.sync_status = SyncState::Synced("Connected".into());
                    let desc = if webdav.is_empty() {
                        st.service_status.zotero_username.clone()
                    } else {
                        Some(format!(
                            "{} · WebDAV configured",
                            st.service_status
                                .zotero_username
                                .as_deref()
                                .unwrap_or("Zotero")
                        ))
                    };
                    st.toast("Connected to Zotero", desc, ToastKind::Success, cx);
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
            ActiveDialog::CustomizeCards => 380.,
            ActiveDialog::NewItem { .. }
            | ActiveDialog::AddByIdentifier
            | ActiveDialog::ZoteroSignIn => 440.,
            ActiveDialog::ImportFile | ActiveDialog::ExportLibrary { .. } => 460.,
            ActiveDialog::SavedSearchBuilder => 500.,
            ActiveDialog::DuplicateMerge | ActiveDialog::PluginManager => 540.,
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
                .render_add_by_identifier_dialog(theme, cx)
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
            ActiveDialog::ImportFile => self.render_import_dialog(theme, cx).into_any_element(),
            ActiveDialog::ExportLibrary { scope } => self
                .render_export_dialog(scope, theme, cx)
                .into_any_element(),
            ActiveDialog::SavedSearchBuilder => self
                .render_saved_search_builder_dialog(theme, cx)
                .into_any_element(),
            ActiveDialog::DuplicateMerge => self
                .render_duplicate_merge_dialog(theme, cx)
                .into_any_element(),
            ActiveDialog::PluginManager => self
                .render_plugin_manager_dialog(theme, cx)
                .into_any_element(),
            ActiveDialog::ZoteroSignIn => self
                .render_zotero_sign_in_dialog(theme, cx)
                .into_any_element(),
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
                    .max_w(px(580.))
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

    fn render_add_by_identifier_dialog(
        &self,
        theme: &ThemeTokens,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let draft = self.dialog_input.read(cx).text().trim().to_owned();
        let (status_badge_label, status_detail, is_detected) = detect_identifier_status(&draft);

        div()
            .flex()
            .flex_col()
            .gap(px(12.))
            .w_full()
            .child(dialog_title("Add Item by Identifier", theme))
            .child(dialog_description(
                "Supports DOI, ISBN, PMID, arXiv ID — resolves via Crossref/OpenAlex/arXiv",
                theme,
            ))
            .child(self.dialog_input.clone())
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .rounded(px(7.))
                    .border_1()
                    .border_color(if is_detected {
                        theme.primary_line
                    } else {
                        theme.border_soft
                    })
                    .bg(if is_detected {
                        theme.primary_tint
                    } else {
                        theme.muted
                    })
                    .px(px(10.))
                    .py(px(7.))
                    .child(icon(
                        if is_detected {
                            "wand-sparkles"
                        } else {
                            "info"
                        },
                        13.,
                        if is_detected {
                            theme.primary
                        } else {
                            theme.muted_foreground
                        },
                    ))
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .flex_1()
                            .min_w_0()
                            .gap(px(1.))
                            .child(
                                div()
                                    .text_size(px(11.5 * theme.scale))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(if is_detected {
                                        theme.primary_deep
                                    } else {
                                        theme.foreground
                                    })
                                    .child(status_badge_label),
                            )
                            .child(
                                div()
                                    .text_size(px(11. * theme.scale))
                                    .text_color(theme.muted_foreground)
                                    .child(status_detail),
                            ),
                    ),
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
                            "dialog-id-cancel",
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
                            "dialog-id-confirm",
                            "Look Up & Add",
                            Some("wand-sparkles"),
                            ButtonVariant::Primary,
                            30.,
                            theme,
                        )
                        .on_click(cx.listener(|this, _, _, cx| this.submit_active_dialog(cx))),
                    ),
            )
    }

    fn render_import_dialog(
        &self,
        theme: &ThemeTokens,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let hover_border = with_alpha(theme.primary, 0.5);
        let mut pills = div().flex().flex_wrap().gap(px(6.)).w_full();

        for (idx, &(fmt_id, label)) in IMPORT_FORMATS.iter().enumerate() {
            let active = self.import_format == fmt_id;
            let fg = if active {
                theme.primary_deep
            } else {
                theme.secondary_foreground
            };

            pills = pills.child(
                div()
                    .id(("import-fmt", idx))
                    .flex()
                    .h(px(28.))
                    .flex_none()
                    .items_center()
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
                        this.import_format = fmt_id.to_owned();
                        cx.notify();
                    }))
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
            .child(dialog_title("Import References", theme))
            .child(dialog_description(
                "Import items from BibTeX, RIS, CSL-JSON, or an existing Zotero SQLite library.",
                theme,
            ))
            .child(dialog_field_label("Source file path", theme, self.dialog_input.clone()))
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
                            .child("Format"),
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
                            "dialog-import-cancel",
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
                            "dialog-import-submit",
                            "Import",
                            Some("upload"),
                            ButtonVariant::Primary,
                            30.,
                            theme,
                        )
                        .on_click(cx.listener(|this, _, _, cx| this.submit_active_dialog(cx))),
                    ),
            )
    }

    fn render_export_dialog(
        &self,
        scope: &str,
        theme: &ThemeTokens,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let hover_border = with_alpha(theme.primary, 0.5);
        let mut pills = div().flex().flex_wrap().gap(px(6.)).w_full();

        for (idx, &(fmt_id, label, ext)) in EXPORT_FORMATS.iter().enumerate() {
            let active = self.export_format == fmt_id;
            let fg = if active {
                theme.primary_deep
            } else {
                theme.secondary_foreground
            };

            pills = pills.child(
                div()
                    .id(("export-fmt", idx))
                    .flex()
                    .h(px(28.))
                    .flex_none()
                    .items_center()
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
                        this.export_format = fmt_id.to_owned();
                        let cur = this.dialog_input.read(cx).text().trim().to_owned();
                        if cur.is_empty() || cur.starts_with("zinc-export.") {
                            this.dialog_input.update(cx, |inp, cx| {
                                inp.set_text(format!("zinc-export.{ext}"), cx);
                            });
                        }
                        cx.notify();
                    }))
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
            .child(dialog_title("Export Library", theme))
            .child(dialog_description(
                &format!("Export {scope} to a standard bibliographic interchange format."),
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
                            .child("Format"),
                    )
                    .child(pills),
            )
            .child(dialog_field_label("Destination path", theme, self.dialog_input.clone()))
            .child(
                div()
                    .mt(px(4.))
                    .flex()
                    .items_center()
                    .justify_end()
                    .gap(px(8.))
                    .child(
                        button(
                            "dialog-export-cancel",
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
                            "dialog-export-submit",
                            "Export",
                            Some("download"),
                            ButtonVariant::Primary,
                            30.,
                            theme,
                        )
                        .on_click(cx.listener(|this, _, _, cx| this.submit_active_dialog(cx))),
                    ),
            )
    }

    fn render_saved_search_builder_dialog(
        &self,
        theme: &ThemeTokens,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let hover_bg = with_alpha(theme.foreground, 0.05);
        let hover_border = with_alpha(theme.primary, 0.5);

        let match_row = div()
            .flex()
            .items_center()
            .gap(px(8.))
            .child(
                div()
                    .text_size(px(12.5 * theme.scale))
                    .text_color(theme.popover_foreground)
                    .child("Match"),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(2.))
                    .rounded(px(7.))
                    .bg(theme.muted)
                    .p(px(2.))
                    .child(
                        div()
                            .id("ss-match-all")
                            .flex()
                            .h(px(24.))
                            .items_center()
                            .rounded(px(5.))
                            .px(px(10.))
                            .cursor_pointer()
                            .when(self.search_match_all, |d| {
                                d.bg(theme.background).shadow(theme.sm_shadow())
                            })
                            .when(!self.search_match_all, |d| {
                                d.hover(move |s| s.bg(hover_bg))
                            })
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.search_match_all = true;
                                cx.notify();
                            }))
                            .child(
                                div()
                                    .text_size(px(12. * theme.scale))
                                    .font_weight(if self.search_match_all {
                                        FontWeight::MEDIUM
                                    } else {
                                        FontWeight::NORMAL
                                    })
                                    .text_color(theme.foreground)
                                    .child("All"),
                            ),
                    )
                    .child(
                        div()
                            .id("ss-match-any")
                            .flex()
                            .h(px(24.))
                            .items_center()
                            .rounded(px(5.))
                            .px(px(10.))
                            .cursor_pointer()
                            .when(!self.search_match_all, |d| {
                                d.bg(theme.background).shadow(theme.sm_shadow())
                            })
                            .when(self.search_match_all, |d| {
                                d.hover(move |s| s.bg(hover_bg))
                            })
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.search_match_all = false;
                                cx.notify();
                            }))
                            .child(
                                div()
                                    .text_size(px(12. * theme.scale))
                                    .font_weight(if !self.search_match_all {
                                        FontWeight::MEDIUM
                                    } else {
                                        FontWeight::NORMAL
                                    })
                                    .text_color(theme.foreground)
                                    .child("Any"),
                            ),
                    ),
            )
            .child(
                div()
                    .text_size(px(12.5 * theme.scale))
                    .text_color(theme.muted_foreground)
                    .child("of the following rules:"),
            );

        let mut field_pills = div().flex().flex_wrap().gap(px(5.)).w_full();
        for (idx, &(fid, label)) in SEARCH_FIELDS.iter().enumerate() {
            let active = self.search_field == fid;
            field_pills = field_pills.child(
                div()
                    .id(("ss-field", idx))
                    .flex()
                    .h(px(26.))
                    .flex_none()
                    .items_center()
                    .rounded(px(6.))
                    .border_1()
                    .px(px(8.))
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
                        this.search_field = fid.to_owned();
                        cx.notify();
                    }))
                    .child(
                        div()
                            .text_size(px(11.5 * theme.scale))
                            .font_weight(if active {
                                FontWeight::MEDIUM
                            } else {
                                FontWeight::NORMAL
                            })
                            .text_color(if active {
                                theme.primary_deep
                            } else {
                                theme.secondary_foreground
                            })
                            .child(label),
                    ),
            );
        }

        let mut op_pills = div().flex().flex_wrap().gap(px(5.)).w_full();
        for (idx, &(oid, label)) in SEARCH_OPERATORS.iter().enumerate() {
            let active = self.search_operator == oid;
            op_pills = op_pills.child(
                div()
                    .id(("ss-op", idx))
                    .flex()
                    .h(px(26.))
                    .flex_none()
                    .items_center()
                    .rounded(px(6.))
                    .border_1()
                    .px(px(8.))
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
                        this.search_operator = oid.to_owned();
                        cx.notify();
                    }))
                    .child(
                        div()
                            .text_size(px(11.5 * theme.scale))
                            .font_weight(if active {
                                FontWeight::MEDIUM
                            } else {
                                FontWeight::NORMAL
                            })
                            .text_color(if active {
                                theme.primary_deep
                            } else {
                                theme.secondary_foreground
                            })
                            .child(label),
                    ),
            );
        }

        let rule_card = div()
            .flex()
            .flex_col()
            .gap(px(8.))
            .rounded(px(8.))
            .border_1()
            .border_color(theme.border)
            .bg(theme.muted)
            .p(px(10.))
            .child(field_pills)
            .child(op_pills)
            .child(self.secondary_input.clone());

        div()
            .flex()
            .flex_col()
            .gap(px(12.))
            .w_full()
            .child(dialog_title("New Saved Search", theme))
            .child(dialog_field_label("Name", theme, self.dialog_input.clone()))
            .child(match_row)
            .child(rule_card)
            .child(
                div()
                    .mt(px(4.))
                    .flex()
                    .items_center()
                    .justify_end()
                    .gap(px(8.))
                    .child(
                        button(
                            "dialog-ss-cancel",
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
                            "dialog-ss-create",
                            "Create Saved Search",
                            Some("search"),
                            ButtonVariant::Primary,
                            30.,
                            theme,
                        )
                        .on_click(cx.listener(|this, _, _, cx| this.submit_active_dialog(cx))),
                    ),
            )
    }

    fn render_duplicate_merge_dialog(
        &self,
        theme: &ThemeTokens,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let (groups, item_titles) = {
            let st = self.state.read(cx);
            let titles: std::collections::HashMap<String, (String, String)> = st
                .items
                .iter()
                .map(|it| {
                    let meta = format!(
                        "{}{}",
                        it.creators_summary,
                        it.year
                            .map(|y| format!(" ({y})"))
                            .unwrap_or_default()
                    );
                    (it.key.clone(), (it.title.clone(), meta))
                })
                .collect();
            (st.duplicate_groups.clone(), titles)
        };

        let mut col = div()
            .flex()
            .flex_col()
            .gap(px(12.))
            .w_full()
            .child(dialog_title("Merge Duplicate Items", theme))
            .child(dialog_description(
                "Choose a duplicate set and pick the master item to keep. Other items in the set are moved to Trash.",
                theme,
            ));

        if groups.is_empty() {
            col = col.child(
                div()
                    .flex()
                    .flex_col()
                    .items_center()
                    .gap(px(6.))
                    .rounded(px(8.))
                    .border_1()
                    .border_color(theme.border_soft)
                    .bg(theme.muted)
                    .py(px(24.))
                    .px(px(16.))
                    .child(icon("circle-check", 22., theme.success_foreground))
                    .child(
                        div()
                            .text_size(px(13. * theme.scale))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(theme.foreground)
                            .child("No duplicate sets detected"),
                    )
                    .child(
                        div()
                            .text_size(px(12. * theme.scale))
                            .text_color(theme.muted_foreground)
                            .child("Your library has no pending duplicate items to merge."),
                    ),
            );
            return col.child(
                div()
                    .mt(px(4.))
                    .flex()
                    .justify_end()
                    .child(
                        button(
                            "dialog-dup-close-empty",
                            "Close",
                            None,
                            ButtonVariant::Primary,
                            30.,
                            theme,
                        )
                        .on_click(cx.listener(|this, _, _, cx| this.close_dialog(cx))),
                    ),
            );
        }

        let active_idx = self.selected_dup_group.min(groups.len() - 1);
        let active_group = &groups[active_idx];
        let active_master = self
            .selected_dup_master
            .clone()
            .filter(|m| active_group.keys.iter().any(|k| k == m))
            .or_else(|| active_group.keys.first().cloned())
            .unwrap_or_default();

        let hover_bg = with_alpha(theme.foreground, 0.04);
        let mut group_list = div()
            .id("dup-groups-scroll")
            .flex()
            .flex_col()
            .gap(px(4.))
            .max_h(px(148.))
            .overflow_y_scroll();

        for (idx, grp) in groups.iter().enumerate() {
            let selected = idx == active_idx;
            let first_key = grp.keys.first().cloned();
            group_list = group_list.child(
                div()
                    .id(("dup-group-row", idx))
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(px(8.))
                    .rounded(px(7.))
                    .border_1()
                    .px(px(10.))
                    .py(px(7.))
                    .cursor_pointer()
                    .when(selected, |d| {
                        d.bg(theme.primary_tint).border_color(theme.primary_line)
                    })
                    .when(!selected, |d| {
                        d.bg(theme.background)
                            .border_color(theme.border_soft)
                            .hover(move |s| s.bg(hover_bg))
                    })
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.selected_dup_group = idx;
                        this.selected_dup_master = first_key.clone();
                        cx.notify();
                    }))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .text_ellipsis()
                            .text_size(px(12.5 * theme.scale))
                            .font_weight(if selected {
                                FontWeight::SEMIBOLD
                            } else {
                                FontWeight::NORMAL
                            })
                            .text_color(theme.foreground)
                            .child(grp.title.clone()),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_none()
                            .items_center()
                            .gap(px(6.))
                            .child(
                                div()
                                    .rounded_full()
                                    .bg(theme.muted)
                                    .px(px(7.))
                                    .py(px(2.))
                                    .text_size(px(10.5 * theme.scale))
                                    .text_color(theme.muted_foreground)
                                    .child(grp.reason.clone()),
                            )
                            .child(
                                div()
                                    .text_size(px(11. * theme.scale))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(theme.muted_foreground)
                                    .child(format!("{} items", grp.keys.len())),
                            ),
                    ),
            );
        }

        let mut master_list = div().flex().flex_col().gap(px(6.)).w_full();
        for (kidx, key) in active_group.keys.iter().enumerate() {
            let is_master = *key == active_master;
            let key_click = key.clone();
            let (title, meta) = item_titles
                .get(key)
                .cloned()
                .unwrap_or_else(|| (active_group.title.clone(), format!("Item key {key}")));

            master_list = master_list.child(
                div()
                    .id(("dup-master-opt", kidx))
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(px(10.))
                    .rounded(px(7.))
                    .border_1()
                    .px(px(10.))
                    .py(px(8.))
                    .cursor_pointer()
                    .when(is_master, |d| {
                        d.bg(theme.primary_tint).border_color(theme.primary_line)
                    })
                    .when(!is_master, |d| {
                        d.bg(theme.background)
                            .border_color(theme.border)
                            .hover(move |s| s.bg(hover_bg))
                    })
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.selected_dup_master = Some(key_click.clone());
                        cx.notify();
                    }))
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .flex_1()
                            .min_w_0()
                            .gap(px(2.))
                            .child(
                                div()
                                    .overflow_hidden()
                                    .whitespace_nowrap()
                                    .text_ellipsis()
                                    .text_size(px(12.5 * theme.scale))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(theme.foreground)
                                    .child(title),
                            )
                            .child(
                                div()
                                    .text_size(px(11. * theme.scale))
                                    .text_color(theme.muted_foreground)
                                    .child(if meta.trim().is_empty() {
                                        format!("Key: {key}")
                                    } else {
                                        format!("{meta} · {key}")
                                    }),
                            ),
                    )
                    .child(if is_master {
                        div()
                            .flex_none()
                            .rounded_full()
                            .bg(theme.primary)
                            .px(px(8.))
                            .py(px(2.))
                            .text_size(px(10.5 * theme.scale))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(theme.primary_foreground)
                            .child("Master")
                            .into_any_element()
                    } else {
                        div()
                            .flex_none()
                            .text_size(px(11. * theme.scale))
                            .text_color(theme.muted_foreground)
                            .child("Merge")
                            .into_any_element()
                    }),
            );
        }

        let merge_master = active_master.clone();
        let merge_keys = active_group.keys.clone();
        let merge_group_id = active_group.id.clone();

        col.child(
            div()
                .flex()
                .flex_col()
                .gap(px(6.))
                .child(
                    div()
                        .text_size(px(11.5 * theme.scale))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(theme.muted_foreground)
                        .child(format!("DETECTED SETS ({})", groups.len())),
                )
                .child(group_list),
        )
        .child(divider(theme))
        .child(
            div()
                .flex()
                .flex_col()
                .gap(px(6.))
                .child(
                    div()
                        .text_size(px(11.5 * theme.scale))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(theme.muted_foreground)
                        .child("CHOOSE MASTER ITEM"),
                )
                .child(master_list),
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
                        "dialog-dup-cancel",
                        "Close",
                        None,
                        ButtonVariant::Outline,
                        30.,
                        theme,
                    )
                    .on_click(cx.listener(|this, _, _, cx| this.close_dialog(cx))),
                )
                .child(
                    button(
                        "dialog-dup-merge",
                        "Merge selected set",
                        Some("copy"),
                        ButtonVariant::Primary,
                        30.,
                        theme,
                    )
                    .on_click(cx.listener(move |this, _, _, cx| {
                        let master = merge_master.clone();
                        let keys = merge_keys.clone();
                        let gid = merge_group_id.clone();
                        this.state.update(cx, |st, cx| {
                            st.merge_duplicates_keep(&master, &keys, cx);
                            st.duplicate_groups.retain(|g| g.id != gid);
                            cx.notify();
                        });
                        this.selected_dup_group = 0;
                        this.selected_dup_master = None;
                        cx.notify();
                    })),
                ),
        )
    }

    fn render_plugin_manager_dialog(
        &self,
        theme: &ThemeTokens,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let (plugins, wasmtime_ready) = {
            let st = self.state.read(cx);
            (st.plugins.plugins.clone(), st.service_status.wasmtime_ready)
        };

        let mut list = div()
            .id("plugin-manager-scroll")
            .flex()
            .flex_col()
            .gap(px(8.))
            .max_h(px(340.))
            .overflow_y_scroll();

        if plugins.is_empty() {
            list = list.child(
                div()
                    .flex()
                    .flex_col()
                    .items_center()
                    .gap(px(6.))
                    .rounded(px(8.))
                    .border_1()
                    .border_color(theme.border_soft)
                    .bg(theme.muted)
                    .py(px(24.))
                    .px(px(16.))
                    .child(icon("puzzle", 22., theme.muted_foreground))
                    .child(
                        div()
                            .text_size(px(13. * theme.scale))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(theme.foreground)
                            .child("No plugins installed"),
                    )
                    .child(
                        div()
                            .text_size(px(12. * theme.scale))
                            .text_color(theme.muted_foreground)
                            .child("Drop .wasm or AOT .cwasm Zinc plugins into your plugins directory."),
                    ),
            );
        } else {
            for (idx, plugin) in plugins.iter().enumerate() {
                let plugin_id = plugin.id.clone();
                let mut header_left = div()
                    .flex()
                    .items_center()
                    .gap(px(6.))
                    .min_w_0()
                    .flex_1()
                    .child(
                        div()
                            .text_size(px(13. * theme.scale))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(theme.foreground)
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .text_ellipsis()
                            .child(plugin.name.clone()),
                    )
                    .child(
                        div()
                            .rounded_full()
                            .bg(theme.muted)
                            .px(px(6.))
                            .py(px(1.))
                            .text_size(px(10.5 * theme.scale))
                            .font_family(theme.font_mono.clone())
                            .text_color(theme.muted_foreground)
                            .child(format!("v{}", plugin.version)),
                    );

                if plugin.aot_cached {
                    header_left = header_left.child(
                        div()
                            .rounded_full()
                            .bg(theme.primary_tint)
                            .border_1()
                            .border_color(theme.primary_line)
                            .px(px(6.))
                            .py(px(1.))
                            .text_size(px(10. * theme.scale))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(theme.primary_deep)
                            .whitespace_nowrap()
                            .child("AOT .cwasm"),
                    );
                }

                let mut perms = div().flex().flex_wrap().gap(px(4.)).w_full();
                for perm in &plugin.permissions {
                    perms = perms.child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(3.))
                            .rounded_full()
                            .border_1()
                            .border_color(theme.border_soft)
                            .bg(theme.muted)
                            .px(px(7.))
                            .py(px(1.))
                            .child(icon("shield", 10., theme.muted_foreground))
                            .child(
                                div()
                                    .text_size(px(10.5 * theme.scale))
                                    .text_color(theme.secondary_foreground)
                                    .child(perm.clone()),
                            ),
                    );
                }

                let mut card = div()
                    .flex()
                    .flex_col()
                    .gap(px(6.))
                    .rounded(px(8.))
                    .border_1()
                    .border_color(theme.border)
                    .bg(theme.background)
                    .p(px(12.))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .gap(px(10.))
                            .child(header_left)
                            .child(
                                toggle_switch(("dialog-plugin-toggle", idx), plugin.enabled, theme)
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        let pid = plugin_id.clone();
                                        this.state.update(cx, |st, cx| {
                                            st.toggle_plugin_enabled(&pid, cx);
                                        });
                                    })),
                            ),
                    );

                if !plugin.description.is_empty() {
                    card = card.child(
                        div()
                            .text_size(px(12. * theme.scale))
                            .text_color(theme.muted_foreground)
                            .child(plugin.description.clone()),
                    );
                }
                if !plugin.permissions.is_empty() {
                    card = card.child(perms);
                }

                list = list.child(card);
            }
        }

        div()
            .flex()
            .flex_col()
            .gap(px(12.))
            .w_full()
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(px(8.))
                    .child(dialog_title("Plugins & Extensions", theme))
                    .child(
                        div()
                            .rounded_full()
                            .bg(if wasmtime_ready {
                                theme.success
                            } else {
                                theme.muted
                            })
                            .px(px(8.))
                            .py(px(2.))
                            .text_size(px(11. * theme.scale))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(if wasmtime_ready {
                                theme.success_foreground
                            } else {
                                theme.muted_foreground
                            })
                            .child(if wasmtime_ready {
                                "Wasmtime 50 AOT"
                            } else {
                                "WASM Sandbox"
                            }),
                    ),
            )
            .child(dialog_description(
                "WebAssembly component plugins run in an isolated capability sandbox.",
                theme,
            ))
            .child(list)
            .child(
                div()
                    .mt(px(4.))
                    .flex()
                    .items_center()
                    .justify_end()
                    .child(
                        button(
                            "dialog-plugins-done",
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

    fn render_zotero_sign_in_dialog(
        &self,
        theme: &ThemeTokens,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        div()
            .flex()
            .flex_col()
            .gap(px(12.))
            .w_full()
            .child(dialog_title("Sign in to Zotero", theme))
            .child(dialog_description(
                "Connect your Zotero account using an API key and optional WebDAV file storage server.",
                theme,
            ))
            .child(dialog_field_label(
                "Zotero API Key",
                theme,
                self.dialog_input.clone(),
            ))
            .child(dialog_field_label(
                "Zotero Username / User ID",
                theme,
                self.secondary_input.clone(),
            ))
            .child(dialog_field_label(
                "WebDAV URL (optional)",
                theme,
                self.tertiary_input.clone(),
            ))
            .child(
                div()
                    .mt(px(4.))
                    .flex()
                    .items_center()
                    .justify_end()
                    .gap(px(8.))
                    .child(
                        button(
                            "dialog-zotero-cancel",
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
                            "dialog-zotero-connect",
                            "Connect & Sync",
                            Some("refresh-cw"),
                            ButtonVariant::Primary,
                            30.,
                            theme,
                        )
                        .on_click(cx.listener(|this, _, _, cx| this.submit_active_dialog(cx))),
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

fn dialog_field_label(
    label: &str,
    theme: &ThemeTokens,
    input: Entity<ZnTextInput>,
) -> impl IntoElement {
    div()
        .flex()
        .flex_col()
        .gap(px(5.))
        .w_full()
        .child(
            div()
                .text_size(px(11.5 * theme.scale))
                .font_weight(FontWeight::MEDIUM)
                .text_color(theme.muted_foreground)
                .child(SharedString::from(label.to_owned())),
        )
        .child(input)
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
        ActiveDialog::ImportFile => "import-file".into(),
        ActiveDialog::ExportLibrary { scope } => format!("export-lib:{scope}"),
        ActiveDialog::SavedSearchBuilder => "saved-search-builder".into(),
        ActiveDialog::DuplicateMerge => "duplicate-merge".into(),
        ActiveDialog::PluginManager => "plugin-manager".into(),
        ActiveDialog::ZoteroSignIn => "zotero-sign-in".into(),
    }
}

fn detect_identifier_status(raw: &str) -> (&'static str, &'static str, bool) {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return (
            "Ready for lookup",
            "Enter a DOI, ISBN, PMID, or arXiv ID to fetch structured metadata.",
            false,
        );
    }
    let lower = trimmed.to_ascii_lowercase();
    let stripped: String = trimmed
        .chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .collect();
    let is_isbn = (stripped.len() == 10 || stripped.len() == 13)
        && stripped
            .chars()
            .all(|c| c.is_ascii_digit() || c == 'X' || c == 'x');
    if lower.starts_with("10.") || lower.contains("doi.org/") || lower.starts_with("doi:") {
        (
            "Detected DOI",
            "Will resolve full metadata via Crossref and OpenAlex.",
            true,
        )
    } else if lower.starts_with("arxiv:") || is_bare_arxiv_id(trimmed) {
        (
            "Detected arXiv ID",
            "Will resolve preprint metadata via the arXiv API.",
            true,
        )
    } else if is_isbn {
        (
            "Detected ISBN",
            "Will resolve book metadata via Open Library / Crossref.",
            true,
        )
    } else if lower.starts_with("pmid:")
        || ((6..=9).contains(&trimmed.len()) && trimmed.chars().all(|c| c.is_ascii_digit()))
    {
        (
            "Detected PMID",
            "Will resolve biomedical metadata via PubMed / Crossref.",
            true,
        )
    } else {
        (
            "Custom identifier",
            "Will attempt resolution via Crossref, OpenAlex, and arXiv.",
            true,
        )
    }
}

fn is_bare_arxiv_id(s: &str) -> bool {
    let Some((left, right)) = s.split_once('.') else {
        return false;
    };
    left.len() == 4
        && left.chars().all(|c| c.is_ascii_digit())
        && (4..=5).contains(&right.len())
        && right.chars().all(|c| c.is_ascii_digit())
}

#[allow(dead_code)]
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
