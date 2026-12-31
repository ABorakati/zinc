//! Settings > Files & Storage: "Watched Folders".
//!
//! Renders the master enable switch, watched folder list (Add Folder…, per-folder enable,
//! recursive toggle, target collection dropdown, post-import file action selector, auto-fetch
//! PDF metadata toggle, import-existing toggle, Scan Now, and Remove), and a compact recent
//! auto-imports indicator.

use gpui::{
    Anchor, Context, Div, Entity, FontWeight, InteractiveElement, IntoElement, ParentElement,
    SharedString, StatefulInteractiveElement, Styled, anchored, deferred, div, px,
};
use zn_i18n::MsgId;
use zn_ui_state::{
    AppState, Collection, WatchedFileAction, WatchedFolderConfig, WatchedImportActivity,
    WatchedImportStatus, abbreviate_folder_path,
};
use zn_ui_theme::{
    ButtonVariant, ThemeTokens, WhenExt, button, icon, toggle_switch, tr, tr_args, tr_plural,
    with_alpha,
};

use crate::controls::{BadgeTone, setting_row, setting_row_block, status_badge};
use crate::sections::SettingMeta;
use crate::view::SettingsView;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum WatchedMenuKind {
    Collection,
    FileAction,
}

const FILE_ACTION_OPTIONS: &[(&str, MsgId, MsgId)] = &[
    (
        "keep",
        MsgId::SettingsWatchedKeepOriginal,
        MsgId::SettingsWatchedKeepOriginalDesc,
    ),
    (
        "storage",
        MsgId::SettingsWatchedMoveStorage,
        MsgId::SettingsWatchedMoveStorageDesc,
    ),
    (
        "subfolder",
        MsgId::SettingsWatchedMoveImported,
        MsgId::SettingsWatchedMoveImportedDesc,
    ),
    (
        "trash",
        MsgId::SettingsWatchedMoveTrash,
        MsgId::SettingsWatchedMoveTrashDesc,
    ),
];

/// Screen-side state for the Watched Folders rows in Settings > Files & Storage.
pub(crate) struct WatchedFoldersSection {
    state: Entity<AppState>,
    open_menu: Option<(String, WatchedMenuKind)>,
}

impl WatchedFoldersSection {
    pub(crate) fn new(state: Entity<AppState>) -> Self {
        Self {
            state,
            open_menu: None,
        }
    }

    pub(crate) fn close_menus(&mut self) {
        self.open_menu = None;
    }

    fn toggle_menu(&mut self, folder_id: String, kind: WatchedMenuKind) {
        let target = (folder_id, kind);
        if self.open_menu.as_ref() == Some(&target) {
            self.open_menu = None;
        } else {
            self.open_menu = Some(target);
        }
    }

    pub(crate) fn render_row(
        &self,
        meta: &'static SettingMeta,
        last: bool,
        theme: &ThemeTokens,
        cx: &mut Context<SettingsView>,
    ) -> Div {
        let (settings, running, collections, activity) = {
            let st = self.state.read(cx);
            (
                st.watched_folders_settings().clone(),
                st.watched_folders_running(),
                st.collections.clone(),
                st.watched_folder_activity().to_vec(),
            )
        };

        match meta.id {
            "files.watched_enabled" => {
                let enabled = settings.enabled;
                let active_count = settings.folders.iter().filter(|f| f.enabled).count();
                let (badge_label, badge_tone) = if enabled && running && active_count > 0 {
                    let n_s = active_count.to_string();
                    (
                        tr_plural(
                            MsgId::SettingsWatchedCountBadge,
                            active_count as u64,
                            &[("n", n_s.as_str())],
                        ),
                        BadgeTone::Success,
                    )
                } else if enabled && active_count > 0 {
                    (tr(MsgId::ChromeAddIdReady), BadgeTone::Primary)
                } else if enabled {
                    (tr(MsgId::SettingsWatchedNoActive), BadgeTone::Muted)
                } else {
                    (tr(MsgId::CommonOff), BadgeTone::Muted)
                };

                let ctrl = div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(10.))
                    .child(status_badge(badge_label, badge_tone, theme))
                    .child(
                        toggle_switch("settings-watched-folders-master", enabled, theme).on_click(
                            cx.listener(move |this, _ev, _window, cx| {
                                this.watched_folders.state.update(cx, |s, cx| {
                                    s.set_watched_folders_enabled(!enabled, cx);
                                });
                                cx.notify();
                            }),
                        ),
                    )
                    .into_any_element();
                setting_row(crate::sections::localized_setting_label(meta).as_ref(), crate::sections::localized_setting_description(meta).as_deref(), last, ctrl, theme)
            }
            _ => {
                let mut container = div().flex().flex_col().gap(px(10.)).w_full();

                // Top toolbar: Add Folder… + Scan All Now
                let mut toolbar = div()
                    .flex()
                    .flex_row()
                    .flex_wrap()
                    .items_center()
                    .gap(px(8.))
                    .child(
                        button(
                            "settings-watched-add-folder",
                            zn_ui_theme::tr(zn_i18n::MsgId::ChromeAddFolderEllipsis),
                            Some("folder-plus"),
                            ButtonVariant::Primary,
                            28.,
                            theme,
                        )
                        .on_click(cx.listener(|this, _ev, _window, cx| {
                            this.watched_folders.close_menus();
                            this.watched_folders.state
                                .update(cx, |s, cx| s.choose_watched_folder_to_add(cx));
                            cx.notify();
                        })),
                    );

                if !settings.folders.is_empty() {
                    toolbar = toolbar.child(
                        button(
                            "settings-watched-scan-all",
                            zn_ui_theme::tr(zn_i18n::MsgId::SettingsWatchedScanAllNow),
                            Some("refresh-cw"),
                            ButtonVariant::Outline,
                            28.,
                            theme,
                        )
                        .on_click(cx.listener(|this, _ev, _window, cx| {
                            this.watched_folders.close_menus();
                            this.watched_folders.state
                                .update(cx, |s, cx| s.scan_watched_folder_now(None, cx));
                            cx.notify();
                        })),
                    );
                }

                container = container.child(toolbar);

                if settings.folders.is_empty() {
                    container = container.child(
                        div()
                            .rounded(px(theme.radius_md))
                            .border_1()
                            .border_color(theme.border)
                            .bg(theme.muted)
                            .px(px(12.))
                            .py(px(10.))
                            .text_size(px(12. * theme.scale))
                            .text_color(theme.muted_foreground)
                            .child(tr(MsgId::SettingsWatchedEmptyHint)),
                    );
                } else {
                    for (idx, folder) in settings.folders.iter().enumerate() {
                        container = container.child(self.render_folder_card(
                            idx,
                            folder,
                            settings.enabled,
                            &collections,
                            theme,
                            cx,
                        ));
                    }
                }

                if !activity.is_empty() {
                    container = container.child(render_recent_activity(&activity, theme));
                }

                setting_row_block(
                    crate::sections::localized_setting_label(meta).as_ref(),
                    crate::sections::localized_setting_description(meta).as_deref(),
                    last,
                    container.into_any_element(),
                    theme,
                )
            }
        }
    }

    fn render_folder_card(
        &self,
        idx: usize,
        folder: &WatchedFolderConfig,
        master_enabled: bool,
        collections: &[Collection],
        theme: &ThemeTokens,
        cx: &mut Context<SettingsView>,
    ) -> Div {
        let folder_id = folder.id.clone();
        let display_path = abbreviate_folder_path(&folder.path);
        let is_active = master_enabled && folder.enabled;
        let enabled = folder.enabled;
        let recursive = folder.recursive;
        let auto_meta = folder.auto_retrieve_metadata;
        let import_existing = folder.import_existing;

        // Top bar: folder icon + path + status badge + toggle + Scan Now + Remove
        let fid_toggle = folder_id.clone();
        let fid_scan = folder_id.clone();
        let fid_remove = folder_id.clone();

        let header = div()
            .flex()
            .flex_row()
            .flex_wrap()
            .items_center()
            .justify_between()
            .gap(px(8.))
            .child(
                div()
                    .flex()
                    .flex_row()
                    .flex_1()
                    .min_w(px(160.))
                    .items_center()
                    .gap(px(8.))
                    .child(icon(
                        "folder",
                        14.,
                        if is_active {
                            theme.primary
                        } else {
                            theme.muted_foreground
                        },
                    ))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .font_family(theme.font_mono.clone())
                            .text_size(px(12. * theme.scale))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(theme.foreground)
                            .child(display_path),
                    )
                    .child(status_badge(
                        if is_active {
                            tr(MsgId::SettingsWatchedWatching)
                        } else {
                            tr(MsgId::DocScanPaused)
                        },
                        if is_active {
                            BadgeTone::Success
                        } else {
                            BadgeTone::Muted
                        },
                        theme,
                    )),
            )
            .child(
                div()
                    .flex()
                    .flex_row()
                    .flex_none()
                    .items_center()
                    .gap(px(6.))
                    .child(
                        toggle_switch(
                            SharedString::from(format!("wf-enable-{idx}")),
                            enabled,
                            theme,
                        )
                        .on_click(cx.listener(
                            move |this, _ev, _window, cx| {
                                let id = fid_toggle.clone();
                                this.watched_folders.state.update(cx, |s, cx| {
                                    s.update_watched_folder(&id, |f| f.enabled = !enabled, cx);
                                });
                                cx.notify();
                            },
                        )),
                    )
                    .child(
                        button(
                            SharedString::from(format!("wf-scan-{idx}")),
                            zn_ui_theme::tr(zn_i18n::MsgId::SettingsWatchedScanNow),
                            Some("refresh-cw"),
                            ButtonVariant::Outline,
                            24.,
                            theme,
                        )
                        .on_click(cx.listener(
                            move |this, _ev, _window, cx| {
                                let id = fid_scan.clone();
                                this.watched_folders.close_menus();
                                this.watched_folders.state
                                    .update(cx, |s, cx| s.scan_watched_folder_now(Some(id), cx));
                                cx.notify();
                            },
                        )),
                    )
                    .child(
                        button(
                            SharedString::from(format!("wf-remove-{idx}")),
                            zn_ui_theme::tr(zn_i18n::MsgId::CommonRemove),
                            Some("trash-2"),
                            ButtonVariant::Outline,
                            24.,
                            theme,
                        )
                        .on_click(cx.listener(
                            move |this, _ev, _window, cx| {
                                let id = fid_remove.clone();
                                this.watched_folders.close_menus();
                                this.watched_folders.state
                                    .update(cx, |s, cx| s.remove_watched_folder(&id, cx));
                                cx.notify();
                            },
                        )),
                    ),
            );

        // Selectors row: Target Collection + After Import action
        let col_open = self.open_menu
            == Some((folder_id.clone(), WatchedMenuKind::Collection));
        let action_open = self.open_menu
            == Some((folder_id.clone(), WatchedMenuKind::FileAction));

        let collection_dropdown = self.render_collection_dropdown(
            idx,
            &folder_id,
            folder.collection_key.as_deref(),
            collections,
            col_open,
            theme,
            cx,
        );
        let action_dropdown = self.render_action_dropdown(
            idx,
            &folder_id,
            &folder.file_action,
            action_open,
            theme,
            cx,
        );

        let selectors = div()
            .flex()
            .flex_row()
            .flex_wrap()
            .items_center()
            .gap_x(px(16.))
            .gap_y(px(8.))
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(8.))
                    .child(
                        div()
                            .text_size(px(11.5 * theme.scale))
                            .text_color(theme.muted_foreground)
                            .whitespace_nowrap()
                            .child(zn_ui_theme::tr(zn_i18n::MsgId::SettingsWatchedTargetCollection)),
                    )
                    .child(collection_dropdown),
            )
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(8.))
                    .child(
                        div()
                            .text_size(px(11.5 * theme.scale))
                            .text_color(theme.muted_foreground)
                            .whitespace_nowrap()
                            .child(zn_ui_theme::tr(zn_i18n::MsgId::SettingsWatchedAfterImport)),
                    )
                    .child(action_dropdown),
            );

        // Toggles row: Recursive, Auto-fetch PDF metadata, Import existing
        let fid_rec = folder_id.clone();
        let fid_meta = folder_id.clone();
        let fid_existing = folder_id;

        let toggles = div()
            .flex()
            .flex_row()
            .flex_wrap()
            .items_center()
            .gap_x(px(16.))
            .gap_y(px(6.))
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(6.))
                    .child(
                        toggle_switch(
                            SharedString::from(format!("wf-recursive-{idx}")),
                            recursive,
                            theme,
                        )
                        .on_click(cx.listener(
                            move |this, _ev, _window, cx| {
                                let id = fid_rec.clone();
                                this.watched_folders.state.update(cx, |s, cx| {
                                    s.update_watched_folder(
                                        &id,
                                        |f| f.recursive = !recursive,
                                        cx,
                                    );
                                });
                                cx.notify();
                            },
                        )),
                    )
                    .child(
                        div()
                            .text_size(px(11.5 * theme.scale))
                            .text_color(theme.foreground)
                            .child(zn_ui_theme::tr(zn_i18n::MsgId::SettingsWatchedIncludeSubfolders)),
                    ),
            )
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(6.))
                    .child(
                        toggle_switch(
                            SharedString::from(format!("wf-meta-{idx}")),
                            auto_meta,
                            theme,
                        )
                        .on_click(cx.listener(
                            move |this, _ev, _window, cx| {
                                let id = fid_meta.clone();
                                this.watched_folders.state.update(cx, |s, cx| {
                                    s.update_watched_folder(
                                        &id,
                                        |f| f.auto_retrieve_metadata = !auto_meta,
                                        cx,
                                    );
                                });
                                cx.notify();
                            },
                        )),
                    )
                    .child(
                        div()
                            .text_size(px(11.5 * theme.scale))
                            .text_color(theme.foreground)
                            .child(zn_ui_theme::tr(zn_i18n::MsgId::SettingsWatchedAutoFetchMeta)),
                    ),
            )
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(6.))
                    .child(
                        toggle_switch(
                            SharedString::from(format!("wf-existing-{idx}")),
                            import_existing,
                            theme,
                        )
                        .on_click(cx.listener(
                            move |this, _ev, _window, cx| {
                                let id = fid_existing.clone();
                                this.watched_folders.state.update(cx, |s, cx| {
                                    s.update_watched_folder(
                                        &id,
                                        |f| f.import_existing = !import_existing,
                                        cx,
                                    );
                                });
                                cx.notify();
                            },
                        )),
                    )
                    .child(
                        div()
                            .text_size(px(11.5 * theme.scale))
                            .text_color(theme.foreground)
                            .child(zn_ui_theme::tr(zn_i18n::MsgId::SettingsWatchedImportExisting)),
                    ),
            );

        div()
            .flex()
            .flex_col()
            .gap(px(10.))
            .rounded(px(theme.radius_md))
            .border_1()
            .border_color(theme.border)
            .bg(theme.muted)
            .px(px(12.))
            .py(px(10.))
            .child(header)
            .child(selectors)
            .child(toggles)
    }

    #[allow(clippy::too_many_arguments)]
    fn render_collection_dropdown(
        &self,
        idx: usize,
        folder_id: &str,
        current_key: Option<&str>,
        collections: &[Collection],
        is_open: bool,
        theme: &ThemeTokens,
        cx: &mut Context<SettingsView>,
    ) -> Div {
        let current_label = current_key
            .and_then(|ck| collections.iter().find(|c| c.key == ck))
            .map(|c| SharedString::from(c.name.clone()))
            .unwrap_or_else(|| tr(MsgId::SettingsWatchedUnfiled));

        let hover_bg = theme.accent;
        let fid_toggle = folder_id.to_owned();
        let trigger = div()
            .id(SharedString::from(format!("wf-col-trigger-{idx}")))
            .flex()
            .flex_row()
            .h(px(theme.fixed_height(26.)))
            .w(px(190.))
            .items_center()
            .justify_between()
            .gap(px(6.))
            .rounded(px(theme.radius_md))
            .border_1()
            .border_color(if is_open { theme.ring } else { theme.input })
            .bg(theme.background)
            .px(px(8.))
            .cursor_pointer()
            .hover(move |s| s.bg(with_alpha(hover_bg, 0.55)))
            .on_click(cx.listener(move |this, _ev, _window, cx| {
                this.watched_folders
                    .toggle_menu(fid_toggle.clone(), WatchedMenuKind::Collection);
                cx.notify();
            }))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .overflow_hidden()
                    .whitespace_nowrap()
                    .text_size(px(12. * theme.scale))
                    .text_color(theme.foreground)
                    .child(current_label),
            )
            .child(icon("chevrons-up-down", 13., theme.muted_foreground));

        let mut wrapper = div()
            .relative()
            .flex()
            .flex_col()
            .items_end()
            .child(trigger);
        if !is_open {
            return wrapper;
        }

        let mut menu = div()
            .id(SharedString::from(format!("wf-col-menu-{idx}")))
            .occlude()
            .min_w(px(210.))
            .max_h(px(240.))
            .overflow_y_scroll()
            .flex()
            .flex_col()
            .gap(px(1.))
            .rounded(px(theme.radius_lg))
            .border_1()
            .border_color(theme.border)
            .bg(theme.popover)
            .p(px(4.))
            .shadow(theme.raised_shadow());

        // "My Library (unfiled)" option
        let none_active = current_key.is_none();
        let fid_none = folder_id.to_owned();
        menu = menu.child(
            div()
                .id(SharedString::from(format!("wf-col-opt-{idx}-none")))
                .flex()
                .flex_none()
                .flex_row()
                .items_center()
                .gap(px(6.))
                .rounded(px(theme.radius_md))
                .px(px(8.))
                .py(px(5.))
                .cursor_pointer()
                .when(none_active, |d| d.bg(theme.accent))
                .hover(move |s| s.bg(hover_bg))
                .on_click(cx.listener(move |this, _ev, _window, cx| {
                    let id = fid_none.clone();
                    this.watched_folders.close_menus();
                    this.watched_folders.state.update(cx, |s, cx| {
                        s.update_watched_folder(&id, |f| f.collection_key = None, cx);
                    });
                    cx.notify();
                }))
                .child(if none_active {
                    icon("check", 12., theme.primary).into_any_element()
                } else {
                    div().size(px(12.)).flex_none().into_any_element()
                })
                .child(
                    div()
                        .text_size(px(12. * theme.scale))
                        .text_color(theme.popover_foreground)
                        .whitespace_nowrap()
                        .child(zn_ui_theme::tr(zn_i18n::MsgId::SettingsWatchedUnfiled)),
                ),
        );

        for (c_idx, col) in collections.iter().enumerate() {
            let active = current_key == Some(col.key.as_str());
            let fid = folder_id.to_owned();
            let col_key = col.key.clone();
            let col_name = col.name.clone();
            menu = menu.child(
                div()
                    .id(SharedString::from(format!("wf-col-opt-{idx}-{c_idx}")))
                    .flex()
                    .flex_none()
                    .flex_row()
                    .items_center()
                    .gap(px(6.))
                    .rounded(px(theme.radius_md))
                    .px(px(8.))
                    .py(px(5.))
                    .cursor_pointer()
                    .when(active, |d| d.bg(theme.accent))
                    .hover(move |s| s.bg(hover_bg))
                    .on_click(cx.listener(move |this, _ev, _window, cx| {
                        let id = fid.clone();
                        let key = col_key.clone();
                        this.watched_folders.close_menus();
                        this.watched_folders.state.update(cx, |s, cx| {
                            s.update_watched_folder(&id, |f| f.collection_key = Some(key), cx);
                        });
                        cx.notify();
                    }))
                    .child(if active {
                        icon("check", 12., theme.primary).into_any_element()
                    } else {
                        div().size(px(12.)).flex_none().into_any_element()
                    })
                    .child(
                        div()
                            .text_size(px(12. * theme.scale))
                            .text_color(theme.popover_foreground)
                            .whitespace_nowrap()
                            .child(col_name),
                    ),
            );
        }

        wrapper = wrapper.child(
            div()
                .absolute()
                .top(px(30.))
                .right_0()
                .child(deferred(
                    anchored()
                        .anchor(Anchor::TopRight)
                        .snap_to_window_with_margin(px(8.))
                        .child(menu),
                )),
        );
        wrapper
    }

    #[allow(clippy::too_many_arguments)]
    fn render_action_dropdown(
        &self,
        idx: usize,
        folder_id: &str,
        current: &WatchedFileAction,
        is_open: bool,
        theme: &ThemeTokens,
        cx: &mut Context<SettingsView>,
    ) -> Div {
        let current_key = current.key();
        let current_label = FILE_ACTION_OPTIONS
            .iter()
            .find(|(k, _, _)| *k == current_key)
            .map(|(_, lbl, _)| tr(*lbl))
            .unwrap_or_else(|| match &current {
                WatchedFileAction::KeepInPlace => tr(MsgId::SettingsWatchedKeepOriginal),
                WatchedFileAction::MoveToStorage => tr(MsgId::SettingsWatchedMoveStorage),
                WatchedFileAction::MoveToSubfolder(name) => {
                    let sub = if name.trim().is_empty() {
                        "Imported"
                    } else {
                        name.trim()
                    };
                    zn_ui_theme::tf(
                        MsgId::SettingsWatchedActionSubfolder,
                        &[("sub", zn_i18n::Arg::Ltr(sub))],
                    )
                }
                WatchedFileAction::TrashOriginal => tr(MsgId::SettingsWatchedMoveTrash),
            });
        let hover_bg = theme.accent;
        let fid_toggle = folder_id.to_owned();

        let trigger = div()
            .id(SharedString::from(format!("wf-act-trigger-{idx}")))
            .flex()
            .flex_row()
            .h(px(theme.fixed_height(26.)))
            .w(px(210.))
            .items_center()
            .justify_between()
            .gap(px(6.))
            .rounded(px(theme.radius_md))
            .border_1()
            .border_color(if is_open { theme.ring } else { theme.input })
            .bg(theme.background)
            .px(px(8.))
            .cursor_pointer()
            .hover(move |s| s.bg(with_alpha(hover_bg, 0.55)))
            .on_click(cx.listener(move |this, _ev, _window, cx| {
                this.watched_folders
                    .toggle_menu(fid_toggle.clone(), WatchedMenuKind::FileAction);
                cx.notify();
            }))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .overflow_hidden()
                    .whitespace_nowrap()
                    .text_size(px(12. * theme.scale))
                    .text_color(theme.foreground)
                    .child(current_label),
            )
            .child(icon("chevrons-up-down", 13., theme.muted_foreground));

        let mut wrapper = div()
            .relative()
            .flex()
            .flex_col()
            .items_end()
            .child(trigger);
        if !is_open {
            return wrapper;
        }

        let mut menu = div()
            .id(SharedString::from(format!("wf-act-menu-{idx}")))
            .occlude()
            .min_w(px(260.))
            .flex()
            .flex_col()
            .gap(px(1.))
            .rounded(px(theme.radius_lg))
            .border_1()
            .border_color(theme.border)
            .bg(theme.popover)
            .p(px(4.))
            .shadow(theme.raised_shadow());

        for (opt_idx, &(key, label_id, hint_id)) in FILE_ACTION_OPTIONS.iter().enumerate() {
            let label = tr(label_id);
            let hint = tr(hint_id);
            let active = key == current_key;
            let fid = folder_id.to_owned();
            menu = menu.child(
                div()
                    .id(SharedString::from(format!("wf-act-opt-{idx}-{opt_idx}")))
                    .flex()
                    .flex_none()
                    .flex_row()
                    .items_center()
                    .justify_between()
                    .gap(px(12.))
                    .rounded(px(theme.radius_md))
                    .px(px(8.))
                    .py(px(5.))
                    .cursor_pointer()
                    .when(active, |d| d.bg(theme.accent))
                    .hover(move |s| s.bg(hover_bg))
                    .on_click(cx.listener(move |this, _ev, _window, cx| {
                        let id = fid.clone();
                        let next_action = WatchedFileAction::from_key(key);
                        this.watched_folders.close_menus();
                        this.watched_folders.state.update(cx, |s, cx| {
                            s.update_watched_folder(&id, |f| f.file_action = next_action, cx);
                        });
                        cx.notify();
                    }))
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap(px(6.))
                            .child(if active {
                                icon("check", 12., theme.primary).into_any_element()
                            } else {
                                div().size(px(12.)).flex_none().into_any_element()
                            })
                            .child(
                                div()
                                    .flex()
                                    .flex_col()
                                    .child(
                                        div()
                                            .text_size(px(12. * theme.scale))
                                            .font_weight(if active {
                                                FontWeight::MEDIUM
                                            } else {
                                                FontWeight::NORMAL
                                            })
                                            .text_color(theme.popover_foreground)
                                            .whitespace_nowrap()
                                            .child(label),
                                    )
                                    .child(
                                        div()
                                            .text_size(px(10.5 * theme.scale))
                                            .text_color(theme.muted_foreground)
                                            .whitespace_nowrap()
                                            .child(hint),
                                    ),
                            ),
                    ),
            );
        }

        wrapper = wrapper.child(
            div()
                .absolute()
                .top(px(30.))
                .right_0()
                .child(deferred(
                    anchored()
                        .anchor(Anchor::TopRight)
                        .snap_to_window_with_margin(px(8.))
                        .child(menu),
                )),
        );
        wrapper
    }
}

fn render_recent_activity(activity: &[WatchedImportActivity], theme: &ThemeTokens) -> Div {
    let mut box_div = div()
        .flex()
        .flex_col()
        .gap(px(6.))
        .rounded(px(theme.radius_md))
        .border_1()
        .border_color(theme.border)
        .bg(theme.background)
        .px(px(12.))
        .py(px(8.))
        .child(
            div()
                .flex()
                .flex_row()
                .items_center()
                .justify_between()
                .child(
                    div()
                        .text_size(px(11. * theme.scale))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(theme.muted_foreground)
                        .child(zn_ui_theme::tr(zn_i18n::MsgId::SettingsWatchedRecentUpper)),
                )
                .child(
                    div()
                        .text_size(px(11. * theme.scale))
                        .text_color(theme.muted_foreground)
                        .child({
                            let count_s = activity.len().to_string();
                            tr_args(
                                MsgId::SettingsWatchedRecentCount,
                                &[("count", count_s.as_str())],
                            )
                        }),
                ),
        );

    for item in activity.iter().take(6) {
        let (badge_text, tone) = match item.status {
            WatchedImportStatus::Matched => (tr(MsgId::SettingsWatchedMatched), BadgeTone::Success),
            WatchedImportStatus::Imported => (tr(MsgId::SettingsWatchedImported), BadgeTone::Primary),
            WatchedImportStatus::Error => (tr(MsgId::ChromeSyncStateError), BadgeTone::Error),
        };
        let mut detail = item.folder_path.clone();
        if let Some(ref note) = item.note
            && !note.trim().is_empty()
        {
            detail.push_str(" · ");
            detail.push_str(note);
        }
        box_div = box_div.child(
            div()
                .flex()
                .flex_row()
                .items_center()
                .justify_between()
                .gap(px(8.))
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .flex_1()
                        .min_w_0()
                        .child(
                            div()
                                .overflow_hidden()
                                .whitespace_nowrap()
                                .text_size(px(12. * theme.scale))
                                .text_color(theme.foreground)
                                .child(item.title.clone()),
                        )
                        .child(
                            div()
                                .overflow_hidden()
                                .whitespace_nowrap()
                                .text_size(px(11. * theme.scale))
                                .text_color(theme.muted_foreground)
                                .child(detail),
                        ),
                )
                .child(status_badge(badge_text, tone, theme)),
        );
    }

    box_div
}
