use gpui::{
    div, point, px, AnyView, App, AppContext, Context, Entity, FontWeight, Hsla,
    InteractiveElement, IntoElement, MouseButton, MouseDownEvent, ParentElement, Render,
    SharedString, StatefulInteractiveElement, Styled, Window,
};
use zn_ui_state::{
    ActiveTab, AppState, MenuAction, PopupMenuItem, ReaderTabInfo, ServiceStatus, SyncState,
    ViewMode, ZoteroSyncAccount,
};
use zn_ui_theme::{hot_call, icon, icon_button, with_alpha, ThemeMode, ThemeTokens, WhenExt};

struct LocalSyncSnapshot {
    on: bool,
    busy: bool,
    error: Option<String>,
    last_read_at: Option<String>,
}

pub struct TopBarView {
    state: Entity<AppState>,
}

impl TopBarView {
    pub fn new(state: Entity<AppState>, cx: &mut Context<Self>) -> Self {
        cx.observe(&state, |_, _, cx| cx.notify()).detach();
        Self { state }
    }

    fn render_inner(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let theme = cx.global::<ThemeTokens>().clone();
        let viewport_w: f32 = window.viewport_size().width.into();
        let eff_w = if viewport_w.is_finite() && viewport_w > 0.0 {
            viewport_w / theme.scale.max(0.75)
        } else {
            1280.0
        };
        let is_compact = eff_w < 640.0;
        let is_narrow = eff_w < 500.0;

        let (
            show_menubar,
            active_tab,
            reader_tabs,
            settings_open,
            left_open,
            right_open,
            sync_status,
            web_sync_running,
            sync_progress,
            web_sync_last_finished,
            zotero_account,
            local_sync,
            service_status,
        ) = {
            let st = self.state.read(cx);
            #[cfg(not(target_arch = "wasm32"))]
            let local_sync = {
                let view = st.zotero_local_view();
                LocalSyncSnapshot {
                    on: view.on,
                    busy: view.on && view.status.busy,
                    error: if view.on { view.status.last_error } else { None },
                    last_read_at: if view.on { view.status.last_read_at } else { None },
                }
            };
            #[cfg(target_arch = "wasm32")]
            let local_sync = LocalSyncSnapshot {
                on: false,
                busy: false,
                error: None,
                last_read_at: None,
            };
            (
                st.show_menubar,
                st.active_tab.clone(),
                st.reader_tabs.clone(),
                st.settings_open,
                st.left_open,
                st.right_open,
                st.sync_status.clone(),
                st.web_sync.is_running(),
                st.web_sync.progress().map(|progress| progress.label.clone()),
                st.web_sync.last_finished_at().map(str::to_owned),
                st.zotero_sync_account(),
                local_sync,
                st.service_status.clone(),
            )
        };

        let on_library = active_tab == ActiveTab::Library;

        let mut root = div()
            .flex()
            .flex_col()
            .flex_none()
            .w_full()
            .bg(theme.topbar)
            .font_family(theme.font_sans.clone());

        if show_menubar {
            root = root.child(self.render_menubar(&theme, cx));
        }

        root.child(
            div()
                .id("topbar-main-row")
                .debug_selector(|| "topbar-main-row".into())
                .flex()
                .h(px(40.))
                .flex_none()
                .w_full()
                .min_w_0()
                .overflow_hidden()
                .items_center()
                .gap(px(if is_narrow { 3. } else { 4. }))
                .border_b_1()
                .border_color(theme.border)
                .bg(theme.topbar)
                .px(px(if is_narrow { 6. } else { 12. }))
                // Left sidebar toggle
                .child(
                    div()
                        .flex_none()
                        .when(!on_library, |d| d.opacity(0.3))
                        .child(
                            icon_button(
                                "topbar-left-toggle",
                                "panel-left",
                                28.,
                                16.,
                                left_open,
                                false,
                                &theme,
                            )
                            .on_click(cx.listener(
                                move |this, _, _, cx| {
                                    if !on_library {
                                        return;
                                    }
                                    this.state.update(cx, |st, cx| {
                                        st.left_open = !st.left_open;
                                        st.save_prefs_now();
                                        cx.notify();
                                    });
                                },
                            )),
                        ),
                )
                // Tab strip (fills remaining space and shrinks tabs gracefully instead of overlapping right controls)
                .child(self.render_tab_strip(
                    &active_tab,
                    &reader_tabs,
                    settings_open,
                    eff_w,
                    &theme,
                    cx,
                ))
                // Right controls
                .child(self.render_right_controls(
                    on_library,
                    right_open,
                    active_tab == ActiveTab::Settings,
                    &sync_status,
                    web_sync_running,
                    sync_progress.as_deref(),
                    web_sync_last_finished.as_deref(),
                    &zotero_account,
                    &local_sync,
                    &service_status,
                    eff_w,
                    is_compact,
                    is_narrow,
                    &theme,
                    cx,
                )),
        )
    }

    fn render_menubar(&self, theme: &ThemeTokens, cx: &mut Context<Self>) -> impl IntoElement {
        const MENUS: &[(&str, &str)] = &[
            ("file", "File"),
            ("edit", "Edit"),
            ("view", "View"),
            ("go", "Go"),
            ("tools", "Tools"),
            ("help", "Help"),
        ];

        let hover_bg = with_alpha(theme.foreground, 0.05);
        let mut row = div()
            .flex()
            .flex_wrap()
            .min_h(px(28.))
            .flex_none()
            .w_full()
            .min_w_0()
            .items_center()
            .gap(px(2.))
            .border_b_1()
            .border_color(theme.border)
            .bg(theme.topbar)
            .px(px(8.))
            .py(px(2.));

        for &(menu_id, label) in MENUS {
            row = row.child(
                div()
                    .id(SharedString::from(format!("menubar-{menu_id}")))
                    .flex()
                    .h(px(24.))
                    .flex_none()
                    .items_center()
                    .rounded(px(4.))
                    .px(px(8.))
                    .cursor_pointer()
                    .hover(move |s| s.bg(hover_bg))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, ev: &MouseDownEvent, _window, cx| {
                            let items = this.build_menubar_items(menu_id, cx);
                            let pos = point(ev.position.x, px(28.));
                            let width = if menu_id == "file" { 290. } else { 244. };
                            this.state.update(cx, |st, cx| {
                                st.open_popup_menu(pos, width, items, cx);
                            });
                        }),
                    )
                    .child(
                        div()
                            .text_size(px(12. * theme.scale))
                            .text_color(theme.muted_foreground)
                            .whitespace_nowrap()
                            .child(label),
                    ),
            );
        }

        row
    }

    fn build_menubar_items(&self, menu_id: &str, cx: &mut Context<Self>) -> Vec<PopupMenuItem> {
        let st = self.state.read(cx);
        match menu_id {
            "file" => {
                let add_id_sc = shortcut_hint(&st, "library.add_by_identifier");
                let sync_sc = shortcut_hint(&st, "app.sync_now");
                vec![
                    menu_action(
                        "New Journal Article…",
                        Some("file-text"),
                        None,
                        false,
                        false,
                        false,
                        MenuAction::OpenNewItemDialog("journalArticle".into()),
                    ),
                    menu_action(
                        "New Book…",
                        Some("book"),
                        None,
                        false,
                        false,
                        false,
                        MenuAction::OpenNewItemDialog("book".into()),
                    ),
                    menu_action(
                        "New Web Page…",
                        Some("globe"),
                        None,
                        false,
                        false,
                        false,
                        MenuAction::OpenNewItemDialog("webpage".into()),
                    ),
                    menu_action(
                        "Add Item by Identifier…",
                        Some("wand-sparkles"),
                        add_id_sc.as_deref(),
                        false,
                        false,
                        false,
                        MenuAction::OpenAddByIdentifierDialog,
                    ),
                    PopupMenuItem::Separator,
                    menu_action(
                        "New Collection…",
                        Some("folder-plus"),
                        None,
                        false,
                        false,
                        false,
                        MenuAction::OpenNewCollectionDialog(None),
                    ),
                    PopupMenuItem::Separator,
                    menu_action(
                        "Import (BibTeX / RIS / Zotero / Mendeley)…",
                        Some("upload"),
                        None,
                        false,
                        false,
                        false,
                        MenuAction::OpenImportDialog,
                    ),
                    menu_action(
                        "Export Library…",
                        Some("download"),
                        None,
                        false,
                        false,
                        false,
                        MenuAction::OpenExportDialog,
                    ),
                    menu_action(
                        "Scan Document Citations (RTF / Markdown)…",
                        Some("file-text"),
                        None,
                        false,
                        false,
                        false,
                        MenuAction::OpenDocumentScanner,
                    ),
                    PopupMenuItem::Separator,
                    menu_action(
                        "First-Run Setup…",
                        Some("sparkles"),
                        None,
                        false,
                        false,
                        false,
                        MenuAction::OpenFirstRun,
                    ),
                    menu_action(
                        "Sync Now",
                        Some("refresh-cw"),
                        sync_sc.as_deref(),
                        false,
                        false,
                        false,
                        MenuAction::SyncNow,
                    ),
                ]
            }
            "edit" => {
                let selected = st.primary_selected.clone();
                let copy_cite_sc = shortcut_hint(&st, "library.copy_citation");
                let copy_bib_sc = shortcut_hint(&st, "library.copy_bibliography");
                let settings_sc = shortcut_hint(&st, "app.settings");
                vec![
                    menu_action(
                        "Copy Citation",
                        Some("quote"),
                        copy_cite_sc.as_deref(),
                        false,
                        false,
                        selected.is_none(),
                        selected
                            .clone()
                            .map(MenuAction::CopyCitation)
                            .unwrap_or(MenuAction::Noop),
                    ),
                    menu_action(
                        "Copy Bibliography",
                        Some("book-open"),
                        copy_bib_sc.as_deref(),
                        false,
                        false,
                        selected.is_none(),
                        selected
                            .map(MenuAction::CopyBibliography)
                            .unwrap_or(MenuAction::Noop),
                    ),
                    PopupMenuItem::Separator,
                    menu_action(
                        "Settings…",
                        Some("settings"),
                        settings_sc.as_deref(),
                        false,
                        false,
                        false,
                        MenuAction::OpenSettingsSection("appearance".into()),
                    ),
                ]
            }
            "view" => {
                let left_sc = shortcut_hint(&st, "app.toggle_sidebar");
                let right_sc = shortcut_hint(&st, "app.toggle_item_pane");
                let menubar_sc = shortcut_hint(&st, "app.toggle_menubar");
                vec![
                    menu_action(
                        "Toggle Left Sidebar",
                        None,
                        left_sc.as_deref(),
                        st.left_open,
                        false,
                        false,
                        MenuAction::ToggleLeftSidebar,
                    ),
                    menu_action(
                        "Toggle Right Inspector",
                        None,
                        right_sc.as_deref(),
                        st.right_open,
                        false,
                        false,
                        MenuAction::ToggleRightPane,
                    ),
                    menu_action(
                        "Menu Bar",
                        None,
                        menubar_sc.as_deref(),
                        st.show_menubar,
                        false,
                        false,
                        MenuAction::ToggleMenubar,
                    ),
                    PopupMenuItem::Separator,
                    menu_action(
                        "Customize Cards…",
                        Some("sliders-horizontal"),
                        None,
                        false,
                        false,
                        false,
                        MenuAction::OpenCustomizeCards,
                    ),
                    PopupMenuItem::Separator,
                    menu_action(
                        "List view",
                        None,
                        None,
                        st.view_mode == ViewMode::Cards,
                        false,
                        false,
                        MenuAction::Noop,
                    ),
                    menu_action(
                        "Classic table",
                        None,
                        None,
                        st.view_mode == ViewMode::Table,
                        false,
                        false,
                        MenuAction::Noop,
                    ),
                    PopupMenuItem::Separator,
                    PopupMenuItem::Heading("Theme".into()),
                    menu_action(
                        "Light",
                        None,
                        None,
                        st.theme_mode == ThemeMode::Light,
                        false,
                        false,
                        MenuAction::SetThemeMode(ThemeMode::Light),
                    ),
                    menu_action(
                        "Dark",
                        None,
                        None,
                        st.theme_mode == ThemeMode::Dark,
                        false,
                        false,
                        MenuAction::SetThemeMode(ThemeMode::Dark),
                    ),
                    menu_action(
                        "System",
                        None,
                        None,
                        st.theme_mode == ThemeMode::System,
                        false,
                        false,
                        MenuAction::SetThemeMode(ThemeMode::System),
                    ),
                ]
            }
            "go" => vec![
                menu_action(
                    "Library",
                    Some("library"),
                    None,
                    false,
                    false,
                    false,
                    MenuAction::Noop,
                ),
                menu_action(
                    "Settings",
                    Some("settings"),
                    None,
                    false,
                    false,
                    false,
                    MenuAction::OpenSettingsSection("appearance".into()),
                ),
            ],
            "tools" => {
                let adv_search_sc = shortcut_hint(&st, "library.advanced_search");
                let sync_sc = shortcut_hint(&st, "app.sync_now");
                let sync_status_sc = shortcut_hint(&st, "app.sync_status");
                let mut items = vec![
                    menu_action(
                        "Quick Cite Picker…",
                        Some("quote"),
                        None,
                        false,
                        false,
                        false,
                        MenuAction::OpenUniversalCitePicker,
                    ),
                    menu_action(
                        "Scan Document Citations (RTF / Markdown)…",
                        Some("file-text"),
                        None,
                        false,
                        false,
                        false,
                        MenuAction::OpenDocumentScanner,
                    ),
                    PopupMenuItem::Separator,
                    menu_action(
                        "Find Duplicates…",
                        Some("copy"),
                        None,
                        false,
                        false,
                        false,
                        MenuAction::OpenDuplicateMerge,
                    ),
                    #[cfg(not(target_arch = "wasm32"))]
                    menu_action(
                        "Find Reference Updates…",
                        Some("refresh-cw"),
                        None,
                        false,
                        false,
                        st.selected_keys.is_empty(),
                        MenuAction::FindReferenceUpdates(st.selected_keys.clone()),
                    ),
                    menu_action(
                        "Manage Plugins…",
                        Some("plug"),
                        None,
                        false,
                        false,
                        false,
                        MenuAction::OpenPluginManager,
                    ),
                    menu_action(
                        "Advanced Search…",
                        Some("search"),
                        adv_search_sc.as_deref(),
                        false,
                        false,
                        false,
                        MenuAction::OpenSavedSearchBuilder,
                    ),
                    PopupMenuItem::Separator,
                    menu_action(
                        "Sync Now",
                        Some("refresh-cw"),
                        sync_sc.as_deref(),
                        false,
                        false,
                        false,
                        MenuAction::SyncNow,
                    ),
                    menu_action(
                        "Sync Status & Conflicts…",
                        Some("cloud"),
                        sync_status_sc.as_deref(),
                        false,
                        false,
                        false,
                        MenuAction::OpenSyncStatus,
                    ),
                    menu_action(
                        "Zotero Account…",
                        Some("key-round"),
                        None,
                        false,
                        false,
                        false,
                        MenuAction::OpenZoteroSignIn,
                    ),
                ];

                let plugin_tools: Vec<_> = st
                    .plugins
                    .menus
                    .iter()
                    .filter(|m| m.location.is_empty() || m.location == "tools")
                    .cloned()
                    .collect();
                if !plugin_tools.is_empty() {
                    items.push(PopupMenuItem::Separator);
                    items.push(PopupMenuItem::Heading("Plugins".into()));
                    for entry in plugin_tools {
                        items.push(PopupMenuItem::Action {
                            label: entry.label,
                            icon: entry.icon.or_else(|| Some("puzzle".into())),
                            shortcut: None,
                            checked: false,
                            danger: false,
                            disabled: false,
                            action: MenuAction::RunPluginAction {
                                plugin_id: entry.plugin_id,
                                action_id: entry.id,
                            },
                        });
                    }
                }

                items.push(PopupMenuItem::Separator);
                items.push(menu_action(
                    "Empty Trash…",
                    Some("trash-2"),
                    None,
                    false,
                    true,
                    false,
                    MenuAction::ConfirmEmptyTrash,
                ));
                items
            }
            "help" => {
                let help_sc = shortcut_hint(&st, "app.shortcut_help");
                vec![
                    menu_action(
                        "Keyboard Shortcuts…",
                        Some("keyboard"),
                        help_sc.as_deref(),
                        false,
                        false,
                        false,
                        MenuAction::OpenShortcutHelp,
                    ),
                menu_action(
                    "Diagnostic Report…",
                    Some("activity"),
                    None,
                    false,
                    false,
                    false,
                    MenuAction::OpenDiagnosticReport,
                ),
                menu_action(
                    "Check for Updates",
                    Some("download"),
                    None,
                    false,
                    false,
                    false,
                    MenuAction::OpenSettingsSection("updates".into()),
                ),
                PopupMenuItem::Separator,
                menu_action(
                    "First-Run Setup…",
                    Some("sparkles"),
                    None,
                    false,
                    false,
                    false,
                    MenuAction::OpenFirstRun,
                ),
                menu_action(
                    "Sync Status & Conflicts…",
                    Some("cloud"),
                    None,
                    false,
                    false,
                    false,
                    MenuAction::OpenSyncStatus,
                ),
                PopupMenuItem::Separator,
                menu_action(
                    "Appearance Settings",
                    Some("palette"),
                    None,
                    false,
                    false,
                    false,
                    MenuAction::OpenSettingsSection("appearance".into()),
                ),
                menu_action(
                    "Citation Settings",
                    Some("quote"),
                    None,
                    false,
                    false,
                    false,
                    MenuAction::OpenSettingsSection("cite".into()),
                ),
                menu_action(
                    "Sync Settings",
                    Some("refresh-cw"),
                    None,
                    false,
                    false,
                    false,
                    MenuAction::OpenSettingsSection("sync".into()),
                ),
            ]
            }
            _ => vec![],
        }
    }

    fn render_tab_strip(
        &self,
        active_tab: &ActiveTab,
        reader_tabs: &[ReaderTabInfo],
        settings_open: bool,
        eff_w: f32,
        theme: &ThemeTokens,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let hover_bg = with_alpha(theme.foreground, 0.05);
        let close_hover_bg = with_alpha(theme.foreground, 0.10);
        let lib_active = *active_tab == ActiveTab::Library;
        let lib_fg = if lib_active {
            theme.foreground
        } else {
            theme.muted_foreground
        };
        let extra_tabs = reader_tabs.len() + usize::from(settings_open);
        let narrow = eff_w < 500.0;
        let compact_library_tab = narrow && extra_tabs > 0;
        let tab_max_w = if eff_w < 440.0 {
            136.
        } else if eff_w < 640.0 {
            168.
        } else {
            224.
        };

        let mut strip = div()
            .id("topbar-tab-strip")
            .debug_selector(|| "topbar-tab-strip".into())
            .flex()
            .flex_1()
            .min_w_0()
            .overflow_hidden()
            .items_center()
            .gap(px(if narrow { 3. } else { 4. }))
            .py(px(4.))
            .pr(px(4.))
            .pl(px(2.));

        // Library tab chip (not closable)
        let mut lib_chip = div()
            .id("topbar-tab-library")
            .flex()
            .h(px(28.))
            .flex_none()
            .items_center()
            .gap(px(6.))
            .rounded(px(6.))
            .px(px(if compact_library_tab { 8. } else { 12. }))
            .cursor_pointer()
            .when(lib_active, |d| {
                d.bg(theme.background)
                    .border_1()
                    .border_color(theme.border)
                    .shadow(theme.sm_shadow())
            })
            .when(!lib_active, |d| d.hover(move |s| s.bg(hover_bg)))
            .on_click(cx.listener(|this, _, _, cx| {
                this.state.update(cx, |st, cx| {
                    st.active_tab = ActiveTab::Library;
                    cx.notify();
                });
            }))
            .child(icon("library", 14., lib_fg));
        if !compact_library_tab {
            lib_chip = lib_chip.child(
                div()
                    .text_size(px(13. * theme.scale))
                    .font_weight(if lib_active {
                        FontWeight::MEDIUM
                    } else {
                        FontWeight::NORMAL
                    })
                    .text_color(lib_fg)
                    .whitespace_nowrap()
                    .child("Library"),
            );
        }
        strip = strip.child(lib_chip);

        // Reader tabs
        for (idx, tab) in reader_tabs.iter().enumerate() {
            let is_active = *active_tab == ActiveTab::Reader(tab.id.clone());
            let fg = if is_active {
                theme.foreground
            } else {
                theme.muted_foreground
            };
            let tab_icon = reader_tab_icon(&tab.content_type);
            let title: SharedString = if tab.title.trim().is_empty() {
                SharedString::from("Reader")
            } else {
                SharedString::from(tab.title.clone())
            };
            let id_for_select = tab.id.clone();
            let id_for_mid = tab.id.clone();
            let id_for_close = tab.id.clone();

            strip = strip.child(
                div()
                    .flex()
                    .h(px(28.))
                    .min_w(px(56.))
                    .max_w(px(tab_max_w))
                    .flex_shrink(1.0)
                    .overflow_hidden()
                    .items_center()
                    .rounded(px(6.))
                    .pr(px(3.))
                    .when(is_active, |d| {
                        d.bg(theme.background)
                            .border_1()
                            .border_color(theme.border)
                            .shadow(theme.sm_shadow())
                    })
                    .when(!is_active, |d| d.hover(move |s| s.bg(hover_bg)))
                    .child(
                        div()
                            .id(("topbar-reader-tab", idx))
                            .flex()
                            .h_full()
                            .min_w_0()
                            .flex_1()
                            .items_center()
                            .gap(px(if narrow { 5. } else { 6. }))
                            .pl(px(if narrow { 8. } else { 12. }))
                            .pr(px(4.))
                            .cursor_pointer()
                            .on_click(cx.listener(move |this, _, _, cx| {
                                let id = id_for_select.clone();
                                this.state.update(cx, |st, cx| {
                                    st.active_tab = ActiveTab::Reader(id);
                                    cx.notify();
                                });
                            }))
                            .on_mouse_down(
                                MouseButton::Middle,
                                cx.listener(move |this, _, _, cx| {
                                    let id = id_for_mid.clone();
                                    this.state.update(cx, |st, cx| {
                                        st.close_reader_tab(&id, cx);
                                    });
                                }),
                            )
                            .child(icon(tab_icon, 14., fg))
                            .child(
                                div()
                                    .min_w_0()
                                    .flex_1()
                                    .overflow_hidden()
                                    .whitespace_nowrap()
                                    .text_ellipsis()
                                    .text_size(px(13. * theme.scale))
                                    .font_weight(if is_active {
                                        FontWeight::MEDIUM
                                    } else {
                                        FontWeight::NORMAL
                                    })
                                    .text_color(fg)
                                    .child(title),
                            ),
                    )
                    .child(
                        div()
                            .id(("topbar-reader-close", idx))
                            .flex()
                            .size(px(22.))
                            .flex_none()
                            .items_center()
                            .justify_center()
                            .rounded(px(4.))
                            .cursor_pointer()
                            .hover(move |s| s.bg(close_hover_bg))
                            .on_click(cx.listener(move |this, _, _, cx| {
                                let id = id_for_close.clone();
                                this.state.update(cx, |st, cx| {
                                    st.close_reader_tab(&id, cx);
                                });
                            }))
                            .child(icon("x", 12., theme.muted_foreground)),
                    ),
            );
        }

        // Settings tab chip (closable, shown when open)
        if settings_open {
            let is_active = *active_tab == ActiveTab::Settings;
            let fg = if is_active {
                theme.foreground
            } else {
                theme.muted_foreground
            };

            strip = strip.child(
                div()
                    .flex()
                    .h(px(28.))
                    .min_w(px(56.))
                    .max_w(px(tab_max_w))
                    .flex_shrink(1.0)
                    .overflow_hidden()
                    .items_center()
                    .rounded(px(6.))
                    .pr(px(3.))
                    .when(is_active, |d| {
                        d.bg(theme.background)
                            .border_1()
                            .border_color(theme.border)
                            .shadow(theme.sm_shadow())
                    })
                    .when(!is_active, |d| d.hover(move |s| s.bg(hover_bg)))
                    .child(
                        div()
                            .id("topbar-settings-tab")
                            .flex()
                            .h_full()
                            .min_w_0()
                            .flex_1()
                            .items_center()
                            .gap(px(if narrow { 5. } else { 6. }))
                            .pl(px(if narrow { 8. } else { 12. }))
                            .pr(px(4.))
                            .cursor_pointer()
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.state.update(cx, |st, cx| {
                                    st.active_tab = ActiveTab::Settings;
                                    cx.notify();
                                });
                            }))
                            .on_mouse_down(
                                MouseButton::Middle,
                                cx.listener(|this, _, _, cx| {
                                    this.state.update(cx, |st, cx| {
                                        st.close_settings(cx);
                                    });
                                }),
                            )
                            .child(icon("settings", 14., fg))
                            .child(
                                div()
                                    .min_w_0()
                                    .flex_1()
                                    .overflow_hidden()
                                    .whitespace_nowrap()
                                    .text_ellipsis()
                                    .text_size(px(13. * theme.scale))
                                    .font_weight(if is_active {
                                        FontWeight::MEDIUM
                                    } else {
                                        FontWeight::NORMAL
                                    })
                                    .text_color(fg)
                                    .child("Settings"),
                            ),
                    )
                    .child(
                        div()
                            .id("topbar-settings-close")
                            .flex()
                            .size(px(22.))
                            .flex_none()
                            .items_center()
                            .justify_center()
                            .rounded(px(4.))
                            .cursor_pointer()
                            .hover(move |s| s.bg(close_hover_bg))
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.state.update(cx, |st, cx| {
                                    st.close_settings(cx);
                                });
                            }))
                            .child(icon("x", 12., theme.muted_foreground)),
                    ),
            );
        }

        strip
    }

    #[allow(clippy::too_many_arguments)]
    fn render_right_controls(
        &self,
        on_library: bool,
        right_open: bool,
        settings_active: bool,
        sync_status: &SyncState,
        web_sync_running: bool,
        sync_progress: Option<&str>,
        web_sync_last_finished: Option<&str>,
        zotero_account: &ZoteroSyncAccount,
        local_sync: &LocalSyncSnapshot,
        service_status: &ServiceStatus,
        eff_w: f32,
        is_compact: bool,
        is_narrow: bool,
        theme: &ThemeTokens,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        enum SyncBadgeVisual {
            Dot(Hsla, &'static str),
            Icon(&'static str, Hsla),
        }

        let hover_bg = with_alpha(theme.foreground, 0.05);

        let services_live = service_status.connector_running || service_status.mcp_enabled;
        let service_dot_color = if services_live {
            theme.primary
        } else {
            with_alpha(theme.muted_foreground, 0.45)
        };
        let service_label = if services_live {
            "Local tools"
        } else {
            "Tools off"
        };
        let service_tooltip = if services_live {
            "Local tools active — Browser Connector, Word add-in, and AI tools (MCP). Click to manage in Settings."
        } else {
            "Local tools are paused. Click to open Integrations settings."
        };

        let online_connected = zotero_account.key_set
            || (!local_sync.on && matches!(sync_status, SyncState::Synced(_)));
        let sync_configured = local_sync.on || zotero_account.key_set;
        let is_syncing = matches!(sync_status, SyncState::Syncing)
            || web_sync_running
            || zotero_account.busy
            || local_sync.busy;
        let sync_error = match sync_status {
            SyncState::Error(err) => {
                let trimmed = err.trim();
                if !trimmed.is_empty() {
                    Some(trimmed)
                } else {
                    local_sync
                        .error
                        .as_deref()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                }
            }
            _ => local_sync
                .error
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty()),
        };
        let has_sync_error =
            matches!(sync_status, SyncState::Error(_)) || local_sync.error.is_some();

        // Keep the top-bar sync pill label strictly compact; put detailed progress,
        // summaries, timestamps, and error messages in the hover tooltip only.
        let (sync_visual, sync_fg, sync_bg, sync_border, sync_label, sync_tooltip): (
            SyncBadgeVisual,
            Hsla,
            Hsla,
            Hsla,
            &'static str,
            String,
        ) = if is_syncing {
            let tip = if let Some(progress) = sync_progress.filter(|s| !s.trim().is_empty()) {
                progress.to_owned()
            } else if zotero_account.busy {
                "Checking your Zotero account…".to_owned()
            } else if local_sync.busy {
                "Syncing with Zotero on this computer…".to_owned()
            } else {
                "Syncing with Zotero…".to_owned()
            };
            (
                SyncBadgeVisual::Icon("refresh-cw", theme.primary),
                theme.primary_deep,
                theme.primary_tint,
                theme.primary_line,
                "Syncing…",
                tip,
            )
        } else if has_sync_error {
            let action_hint = if sync_configured {
                "Click to retry sync"
            } else {
                "Click to open Sync settings"
            };
            let tip = match sync_error {
                Some(msg) => format!("Sync error: {msg} · {action_hint}"),
                None => format!("Sync error · {action_hint}"),
            };
            (
                SyncBadgeVisual::Icon("circle-alert", theme.destructive),
                theme.destructive,
                theme.error,
                with_alpha(theme.destructive, 0.35),
                "Sync error",
                tip,
            )
        } else if local_sync.on {
            let mut parts = vec!["Syncing with Zotero on this computer".to_owned()];
            if let SyncState::Synced(summary) = sync_status {
                let s = summary.trim();
                if !s.is_empty() && s != "Zotero library is up to date" {
                    parts.push(s.to_owned());
                }
            }
            if let Some(ts) = local_sync
                .last_read_at
                .as_deref()
                .filter(|s| !s.is_empty())
            {
                parts.push(format!("Last synced {}", format_sync_time(ts)));
            }
            parts.push("Click to sync now".to_owned());
            (
                SyncBadgeVisual::Icon("hard-drive", theme.success_foreground),
                theme.success_foreground,
                with_alpha(theme.success, 0.65),
                with_alpha(theme.success_foreground, 0.22),
                "Local sync",
                parts.join(" · "),
            )
        } else if online_connected {
            let username = {
                let acct = zotero_account.username.trim();
                if !acct.is_empty() {
                    Some(acct)
                } else {
                    service_status
                        .zotero_username
                        .as_deref()
                        .map(str::trim)
                        .filter(|u| !u.is_empty())
                }
            };
            let mut parts = vec![match username {
                Some(u) => format!("Connected to Zotero as {u}"),
                None => "Connected to Zotero".to_owned(),
            }];
            if let SyncState::Synced(summary) = sync_status {
                let s = summary.trim();
                if !s.is_empty() && s != "Connected" && s != "Synced" {
                    parts.push(s.to_owned());
                }
            }
            if let Some(ts) = web_sync_last_finished.filter(|s| !s.is_empty()) {
                parts.push(format!("Last synced {}", format_sync_time(ts)));
            }
            parts.push("Click to sync now".to_owned());
            (
                SyncBadgeVisual::Dot(theme.success_foreground, "circle-check"),
                theme.success_foreground,
                with_alpha(theme.success, 0.65),
                with_alpha(theme.success_foreground, 0.22),
                "Connected",
                parts.join(" · "),
            )
        } else {
            (
                SyncBadgeVisual::Icon("refresh-cw", theme.muted_foreground),
                theme.muted_foreground,
                Hsla::transparent_black(),
                theme.border_soft,
                "Sync off",
                "Zotero sync is off · Click to set up sync".to_owned(),
            )
        };

        let show_service_pill = eff_w >= 540.0;
        let show_service_label = !is_compact;
        let show_sync_label = !is_narrow;

        let mut controls = div()
            .id("topbar-right-controls")
            .debug_selector(|| "topbar-right-controls".into())
            .flex()
            .flex_none()
            .items_center()
            .gap(px(if is_narrow { 2. } else { 4. }));

        // Badge 1: Local tools status pill (click opens Integrations settings)
        if show_service_pill {
            let mut svc = div()
                .id("topbar-service-status")
                .flex()
                .h(px(24.))
                .flex_none()
                .items_center()
                .gap(px(5.))
                .rounded_full()
                .border_1()
                .border_color(if services_live {
                    theme.border
                } else {
                    theme.border_soft
                })
                .bg(if services_live {
                    with_alpha(theme.foreground, 0.04)
                } else {
                    Hsla::transparent_black()
                })
                .px(px(if show_service_label { 8. } else { 7. }))
                .cursor_pointer()
                .hover(move |s| s.bg(hover_bg))
                .tooltip(topbar_tooltip(service_tooltip))
                .on_click(cx.listener(|this, _, _, cx| {
                    this.state.update(cx, |st, cx| {
                        st.open_settings(Some("integrations"), cx);
                    });
                }))
                .child(
                    div()
                        .size(px(6.))
                        .flex_none()
                        .rounded_full()
                        .bg(service_dot_color),
                );
            if show_service_label {
                svc = svc.child(
                    div()
                        .text_size(px(11.5 * theme.scale))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(if services_live {
                            theme.foreground
                        } else {
                            theme.muted_foreground
                        })
                        .whitespace_nowrap()
                        .child(service_label),
                );
            }
            controls = controls.child(svc);
        }

        // Badge 2: Zotero sync status pill (icon-only on narrow screens)
        let sync_indicator = match sync_visual {
            SyncBadgeVisual::Dot(color, fallback_icon) => {
                if show_sync_label {
                    div()
                        .size(px(6.))
                        .flex_none()
                        .rounded_full()
                        .bg(color)
                        .into_any_element()
                } else {
                    icon(fallback_icon, 13., color).into_any_element()
                }
            }
            SyncBadgeVisual::Icon(name, color) => icon(name, 13., color).into_any_element(),
        };
        let mut sync_btn = div()
            .id("topbar-sync-btn")
            .flex()
            .h(px(24.))
            .when(!show_sync_label, |d| d.w(px(28.)).justify_center())
            .when(show_sync_label, |d| d.gap(px(5.)).px(px(9.)))
            .flex_none()
            .items_center()
            .rounded_full()
            .border_1()
            .border_color(sync_border)
            .bg(sync_bg)
            .cursor_pointer()
            .hover(move |s| s.bg(hover_bg))
            .tooltip(topbar_tooltip(sync_tooltip))
            .on_click(cx.listener(|this, _, _, cx| {
                this.state.update(cx, |st, cx| {
                    #[cfg(not(target_arch = "wasm32"))]
                    if st.zotero_local_view().on {
                        st.zotero_local_sync_now(cx);
                        return;
                    }
                    if st.zotero_sync_account().key_set {
                        st.run_menu_action(MenuAction::SyncNow, cx);
                    } else {
                        st.open_settings(Some("sync"), cx);
                    }
                });
            }))
            .child(sync_indicator);
        if show_sync_label {
            sync_btn = sync_btn.child(
                div()
                    .text_size(px(11.5 * theme.scale))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(sync_fg)
                    .whitespace_nowrap()
                    .child(sync_label),
            );
        }
        controls = controls.child(sync_btn);

        controls
            // Right pane toggle
            .child(
                div()
                    .flex_none()
                    .when(!on_library, |d| d.opacity(0.3))
                    .child(
                        icon_button(
                            "topbar-right-toggle",
                            "panel-right",
                            28.,
                            16.,
                            right_open,
                            false,
                            theme,
                        )
                        .on_click(cx.listener(move |this, _, _, cx| {
                            if !on_library {
                                return;
                            }
                            this.state.update(cx, |st, cx| {
                                st.right_open = !st.right_open;
                                st.save_prefs_now();
                                cx.notify();
                            });
                        })),
                    ),
            )
            // Settings gear
            .child(
                icon_button(
                    "topbar-settings-gear",
                    "settings",
                    28.,
                    16.,
                    false,
                    settings_active,
                    theme,
                )
                .on_click(cx.listener(|this, _, _, cx| {
                    this.state.update(cx, |st, cx| {
                        st.open_settings(None, cx);
                    });
                })),
            )
    }
}

impl Render for TopBarView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        hot_call(|| self.render_inner(window, cx))
    }
}

fn reader_tab_icon(content_type: &str) -> &'static str {
    let ct = content_type.to_ascii_lowercase();
    if ct.contains("epub") {
        "book-open"
    } else if ct.contains("html") || ct.contains("web") {
        "globe"
    } else {
        "file-text"
    }
}

struct TopBarTooltip(SharedString);

impl Render for TopBarTooltip {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.global::<ThemeTokens>();
        div()
            .px(px(8.))
            .py(px(5.))
            .max_w(px(340.))
            .rounded(px(6.))
            .border_1()
            .border_color(theme.border)
            .bg(theme.popover)
            .shadow(theme.sm_shadow())
            .font_family(theme.font_sans.clone())
            .text_size(px(11.5 * theme.scale))
            .line_height(px(15. * theme.scale))
            .text_color(theme.popover_foreground)
            .child(self.0.clone())
    }
}

fn topbar_tooltip(
    text: impl Into<SharedString>,
) -> impl Fn(&mut Window, &mut App) -> AnyView + 'static {
    let text = text.into();
    move |_window, cx| cx.new(|_| TopBarTooltip(text.clone())).into()
}

fn format_sync_time(iso: &str) -> String {
    iso.get(..16).unwrap_or(iso).replace('T', " ")
}

fn shortcut_hint(st: &AppState, id: &str) -> Option<String> {
    let text = st.shortcuts.display(id);
    (text != "Not set").then_some(text)
}

fn menu_action(
    label: &str,
    icon_name: Option<&str>,
    shortcut: Option<&str>,
    checked: bool,
    danger: bool,
    disabled: bool,
    action: MenuAction,
) -> PopupMenuItem {
    PopupMenuItem::Action {
        label: label.to_owned(),
        icon: icon_name.map(str::to_owned),
        shortcut: shortcut.map(str::to_owned),
        checked,
        danger,
        disabled,
        action,
    }
}
