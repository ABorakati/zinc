use gpui::{
    div, point, px, App, AppContext, Context, Entity, FontWeight, Hsla, InteractiveElement,
    IntoElement, MouseButton, MouseDownEvent, ParentElement, Pixels, Point, Render, SharedString,
    StatefulInteractiveElement, Styled, Window,
};
use zn_ui_state::{
    ActiveTab, AppState, MenuAction, NoteTabInfo, PopupMenuItem, ReaderTabInfo, ViewMode,
};
use zn_ui_theme::{
    hot_call, icon, icon_button, is_web_snapshot_content_type, resolve_top_chrome,
    window_control_buttons, window_drag_area, windows_caption_buttons, with_alpha, ThemeMode,
    ThemeTokens, TopChromePlatform, WhenExt, WindowDragState, MACOS_TRAFFIC_LIGHTS_INSET_PX,
};

#[derive(Clone)]
struct DragTabPayload {
    tab: ActiveTab,
    title: SharedString,
    icon: &'static str,
    index: usize,
}

struct DragTabGhost {
    title: SharedString,
    icon: &'static str,
}

impl Render for DragTabGhost {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.global::<ThemeTokens>();
        div()
            .flex()
            .items_center()
            .gap(px(6.))
            .rounded(px(8.))
            .border_1()
            .border_color(theme.primary_line)
            .bg(theme.popover)
            .px(px(10.))
            .py(px(5.))
            .shadow(theme.raised_shadow())
            .child(icon(self.icon, 14., theme.primary))
            .child(
                div()
                    .max_w(px(200.))
                    .overflow_hidden()
                    .whitespace_nowrap()
                    .text_ellipsis()
                    .text_size(px(12.5 * theme.scale))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(theme.popover_foreground)
                    .child(self.title.clone()),
            )
    }
}

pub struct TopBarView {
    state: Entity<AppState>,
    /// Where the desktop does not draw a title bar (GNOME on Wayland), the empty parts of the top
    /// bar stand in for one.
    window_drag: WindowDragState,
}

impl TopBarView {
    pub fn new(state: Entity<AppState>, cx: &mut Context<Self>) -> Self {
        cx.observe(&state, |_, _, cx| cx.notify()).detach();
        Self {
            state,
            window_drag: WindowDragState::default(),
        }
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
        let is_narrow = eff_w < 500.0;

        let (
            show_menubar,
            active_tab,
            closable_tabs,
            reader_tabs,
            note_tabs,
            left_open,
            right_open,
            active_custom_titlebar,
            top_chrome_override,
        ) = {
            let st = self.state.read(cx);
            (
                st.show_menubar,
                st.active_tab.clone(),
                st.closable_tabs_in_order(),
                st.reader_tabs.clone(),
                st.note_tabs.clone(),
                st.left_open,
                st.right_open,
                st.active_custom_titlebar,
                st.top_chrome_override,
            )
        };

        let chrome = resolve_top_chrome(window, active_custom_titlebar, top_chrome_override);
        let draws_title_bar = chrome != TopChromePlatform::NativeServer;
        let macos_traffic_inset =
            matches!(chrome, TopChromePlatform::MacOs) && !window.is_fullscreen();
        #[cfg(target_os = "macos")]
        if macos_traffic_inset {
            window.set_traffic_light_position(point(
                px(zn_ui_theme::MACOS_TRAFFIC_LIGHT_X_PX),
                px(zn_ui_theme::macos_traffic_light_y(show_menubar)),
            ));
        }
        let main_macos_inset = !show_menubar && macos_traffic_inset;
        let main_win_buttons = !show_menubar && matches!(chrome, TopChromePlatform::Windows);
        let main_linux_buttons = !show_menubar && matches!(chrome, TopChromePlatform::LinuxClient);
        let side_pad = if is_narrow { 6. } else { 12. };

        let on_library = active_tab == ActiveTab::Library;

        let mut root = div()
            .flex()
            .flex_col()
            .flex_none()
            .w_full()
            .bg(theme.topbar)
            .font_family(theme.font_sans.clone());

        if show_menubar {
            root = root.child(self.render_menubar(
                window,
                &theme,
                chrome,
                macos_traffic_inset,
                is_narrow,
                cx,
            ));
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
                .pl(px(if main_macos_inset { 0. } else { side_pad }))
                .pr(px(if main_win_buttons { 0. } else { side_pad }))
                // macOS traffic-light spacer when menubar is hidden
                .when(main_macos_inset, |row| {
                    row.child(
                        window_drag_area("topbar-macos-traffic-spacer", &self.window_drag)
                            .debug_selector(|| "topbar-macos-traffic-spacer".into())
                            .flex_none()
                            .w(px(MACOS_TRAFFIC_LIGHTS_INSET_PX))
                            .h_full(),
                    )
                })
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
                            .debug_selector(|| "topbar-left-toggle".into())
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
                    &closable_tabs,
                    &reader_tabs,
                    &note_tabs,
                    eff_w,
                    draws_title_bar,
                    &theme,
                    cx,
                ))
                // Right controls
                .child(self.render_right_controls(
                    on_library,
                    right_open,
                    active_tab == ActiveTab::Settings,
                    is_narrow,
                    main_win_buttons,
                    &theme,
                    cx,
                ))
                .when(main_win_buttons, |row| {
                    row.child(windows_caption_buttons(window, 40.0, is_narrow, &theme))
                })
                .when(main_linux_buttons, |row| {
                    row.child(window_control_buttons(window, &theme))
                }),
        )
    }

    fn render_menubar(
        &self,
        window: &mut Window,
        theme: &ThemeTokens,
        chrome: TopChromePlatform,
        macos_traffic_inset: bool,
        is_narrow: bool,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        const MENUS: &[(&str, &str)] = &[
            ("file", "File"),
            ("edit", "Edit"),
            ("view", "View"),
            ("go", "Go"),
            ("tools", "Tools"),
            ("help", "Help"),
        ];

        let draws_title_bar = chrome != TopChromePlatform::NativeServer;
        let is_win = matches!(chrome, TopChromePlatform::Windows);
        let is_linux_csd = matches!(chrome, TopChromePlatform::LinuxClient);
        let hover_bg = with_alpha(theme.foreground, 0.05);
        let mut row = div()
            .id("topbar-menubar")
            .debug_selector(|| "topbar-menubar".into())
            .flex()
            .when(is_win, |d| d.h(px(28.)).overflow_hidden())
            .when(!is_win, |d| d.flex_wrap().min_h(px(28.)))
            .flex_none()
            .w_full()
            .min_w_0()
            .items_center()
            .gap(px(2.))
            .border_b_1()
            .border_color(theme.border)
            .bg(theme.topbar)
            .pl(px(if macos_traffic_inset { 0. } else { 8. }))
            .pr(px(if is_win { 0. } else { 8. }))
            .py(px(if is_win { 0. } else { 2. }));

        if macos_traffic_inset {
            row = row.child(
                window_drag_area("topbar-macos-traffic-spacer", &self.window_drag)
                    .debug_selector(|| "topbar-macos-traffic-spacer".into())
                    .flex_none()
                    .w(px(MACOS_TRAFFIC_LIGHTS_INSET_PX))
                    .h(px(28.)),
            );
        }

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

        if draws_title_bar {
            row = row.child(
                window_drag_area("menubar-drag-area", &self.window_drag)
                    .debug_selector(|| "menubar-drag-area".into())
                    .flex_1()
                    .min_w(px(24.))
                    .h(px(if is_win { 28. } else { 24. })),
            );
        }

        if is_win {
            row = row.child(windows_caption_buttons(window, 28.0, is_narrow, theme));
        } else if is_linux_csd {
            row = row.child(window_control_buttons(window, theme));
        }

        row
    }

    fn build_menubar_items(&self, menu_id: &str, cx: &mut Context<Self>) -> Vec<PopupMenuItem> {
        let st = self.state.read(cx);
        match menu_id {
            "file" => {
                let add_id_sc = shortcut_hint(&st, "library.add_by_identifier");
                let sync_sc = shortcut_hint(&st, "app.sync_now");
                let mut items = vec![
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
                ];
                #[cfg(not(target_arch = "wasm32"))]
                items.push(menu_action(
                    "Open .bib File…",
                    Some("file-text"),
                    None,
                    false,
                    false,
                    false,
                    MenuAction::OpenBibFile,
                ));
                items.extend([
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
                ]);
                items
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
                        "What's New…",
                        Some("sparkles"),
                        None,
                        false,
                        false,
                        false,
                        MenuAction::OpenWhatsNew,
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

    #[allow(clippy::too_many_arguments)]
    fn render_tab_strip(
        &self,
        active_tab: &ActiveTab,
        closable_tabs: &[ActiveTab],
        reader_tabs: &[ReaderTabInfo],
        note_tabs: &[NoteTabInfo],
        eff_w: f32,
        draws_title_bar: bool,
        theme: &ThemeTokens,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let tab_hover_bg = with_alpha(theme.foreground, 0.08);
        let close_hover_bg = with_alpha(theme.foreground, 0.12);
        let hover_fg = theme.foreground;
        let drop_bg = with_alpha(theme.primary, 0.10);
        let drop_border = theme.primary;
        let lib_active = *active_tab == ActiveTab::Library;
        let lib_fg = if lib_active {
            theme.foreground
        } else {
            theme.muted_foreground
        };
        let extra_tabs = closable_tabs.len();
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

        // Library tab chip (pinned first, not draggable, not closable)
        let lib_group = SharedString::from("topbar-tab-library");
        let mut lib_chip = div()
            .id("topbar-tab-library")
            .debug_selector(|| "topbar-tab-library".into())
            .group(lib_group.clone())
            .flex()
            .h(px(30.))
            .flex_none()
            .items_center()
            .gap(px(6.))
            .rounded(px(6.))
            .border_1()
            .px(px(if compact_library_tab { 8. } else { 12. }))
            .cursor_pointer()
            .when(lib_active, |d| {
                d.bg(theme.background)
                    .border_color(theme.border)
                    .shadow(theme.sm_shadow())
            })
            .when(!lib_active, |d| {
                d.border_color(Hsla::transparent_black())
                    .hover(move |s| s.bg(tab_hover_bg))
            })
            .on_click(cx.listener(|this, _, _, cx| {
                this.state.update(cx, |st, cx| {
                    st.active_tab = ActiveTab::Library;
                    cx.notify();
                });
            }))
            .child(
                icon("library", 14., lib_fg).when(!lib_active, |el| {
                    el.group_hover(lib_group.clone(), move |s| s.text_color(hover_fg))
                }),
            );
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
                    .when(!lib_active, |d| {
                        d.group_hover(lib_group, move |s| s.text_color(hover_fg))
                    })
                    .child("Library"),
            );
        }
        strip = strip.child(lib_chip);

        // Closable tabs in user-reordered order (drag-to-reorder enabled)
        for (target_index, tab) in closable_tabs.iter().enumerate() {
            let (chip_id, inner_id, close_id, tab_icon, title, is_settings) = match tab {
                ActiveTab::Library => continue,
                ActiveTab::Reader(id) => {
                    let info = reader_tabs.iter().find(|t| t.id == *id);
                    let tab_icon = info
                        .map(|t| reader_tab_icon(&t.content_type))
                        .unwrap_or("file-text");
                    let title: SharedString = info
                        .map(|t| t.title.trim())
                        .filter(|s| !s.is_empty())
                        .map(|s| SharedString::from(s.to_owned()))
                        .unwrap_or_else(|| SharedString::from("Reader"));
                    (
                        SharedString::from(format!("topbar-tab-reader-{id}")),
                        SharedString::from(format!("topbar-reader-tab-{id}")),
                        SharedString::from(format!("topbar-reader-close-{id}")),
                        tab_icon,
                        title,
                        false,
                    )
                }
                ActiveTab::Note(id) => {
                    let info = note_tabs.iter().find(|t| t.id == *id);
                    let title: SharedString = info
                        .map(|t| t.title.trim())
                        .filter(|s| !s.is_empty())
                        .map(|s| SharedString::from(s.to_owned()))
                        .unwrap_or_else(|| SharedString::from("Untitled Note"));
                    (
                        SharedString::from(format!("topbar-tab-note-{id}")),
                        SharedString::from(format!("topbar-note-tab-{id}")),
                        SharedString::from(format!("topbar-note-close-{id}")),
                        "file-pen",
                        title,
                        false,
                    )
                }
                ActiveTab::NewTab(id) => (
                    SharedString::from(format!("topbar-tab-new-{id}")),
                    SharedString::from(format!("topbar-new-tab-inner-{id}")),
                    SharedString::from(format!("topbar-new-close-{id}")),
                    "sparkles",
                    SharedString::from("New Tab"),
                    false,
                ),
                ActiveTab::Settings => (
                    SharedString::from("topbar-settings-tab-chip"),
                    SharedString::from("topbar-settings-tab"),
                    SharedString::from("topbar-settings-close"),
                    "settings",
                    SharedString::from("Settings"),
                    true,
                ),
            };

            let is_active = active_tab == tab;
            let fg = if is_active {
                theme.foreground
            } else {
                theme.muted_foreground
            };
            let chip_group = chip_id.clone();
            let tab_for_select = tab.clone();
            let tab_for_mid = tab.clone();
            let tab_for_close = tab.clone();
            let target_for_drag_over = tab.clone();
            let target_for_drop = tab.clone();
            let drag_payload = DragTabPayload {
                tab: tab.clone(),
                title: title.clone(),
                icon: tab_icon,
                index: target_index,
            };

            let mut inner = div()
                .id(inner_id)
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
                    let target = tab_for_select.clone();
                    this.state.update(cx, |st, cx| {
                        st.active_tab = target;
                        cx.notify();
                    });
                }))
                .on_mouse_down(
                    MouseButton::Middle,
                    cx.listener(move |this, _, _, cx| {
                        let target = tab_for_mid.clone();
                        this.state.update(cx, |st, cx| {
                            close_tab(st, &target, cx);
                        });
                    }),
                )
                .child(
                    icon(tab_icon, 14., fg).when(!is_active, |el| {
                        el.group_hover(chip_group.clone(), move |s| s.text_color(hover_fg))
                    }),
                )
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
                        .when(!is_active, |d| {
                            d.group_hover(chip_group.clone(), move |s| s.text_color(hover_fg))
                        })
                        .child(title),
                );
            if is_settings {
                inner = inner.debug_selector(|| "topbar-settings-tab".into());
            }

            let mut close_btn = div()
                .id(close_id)
                .flex()
                .size(px(22.))
                .flex_none()
                .items_center()
                .justify_center()
                .rounded(px(4.))
                .cursor_pointer()
                .hover(move |s| s.bg(close_hover_bg))
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .on_click(cx.listener(move |this, _, _, cx| {
                    let target = tab_for_close.clone();
                    this.state.update(cx, |st, cx| {
                        close_tab(st, &target, cx);
                    });
                }))
                .child(icon("x", 12., theme.muted_foreground));
            if is_settings {
                close_btn = close_btn.debug_selector(|| "topbar-settings-close".into());
            }

            strip = strip.child(
                div()
                    .id(chip_id)
                    .group(chip_group)
                    .flex()
                    .h(px(30.))
                    .min_w(px(56.))
                    .max_w(px(tab_max_w))
                    .flex_shrink(1.0)
                    .overflow_hidden()
                    .items_center()
                    .rounded(px(6.))
                    .border_1()
                    .pr(px(3.))
                    .cursor_pointer()
                    .when(is_active, |d| {
                        d.bg(theme.background)
                            .border_color(theme.border)
                            .shadow(theme.sm_shadow())
                    })
                    .when(!is_active, |d| {
                        d.border_color(Hsla::transparent_black())
                            .hover(move |s| s.bg(tab_hover_bg))
                    })
                    .on_drag(
                        drag_payload,
                        |payload: &DragTabPayload,
                         _pos: Point<Pixels>,
                         _window: &mut Window,
                         cx: &mut App| {
                            cx.new(|_| DragTabGhost {
                                title: payload.title.clone(),
                                icon: payload.icon,
                            })
                        },
                    )
                    .drag_over::<DragTabPayload>(
                        move |style, payload: &DragTabPayload, _window, _cx| {
                            if payload.tab == target_for_drag_over {
                                return style;
                            }
                            let s = style.bg(drop_bg).border_color(drop_border);
                            if payload.index < target_index {
                                s.border_r_2()
                            } else {
                                s.border_l_2()
                            }
                        },
                    )
                    .on_drop::<DragTabPayload>(cx.listener(
                        move |this, payload: &DragTabPayload, _window, cx| {
                            if payload.tab != target_for_drop {
                                let dragged = payload.tab.clone();
                                let target = target_for_drop.clone();
                                let place_after = payload.index < target_index;
                                this.state.update(cx, |st, cx| {
                                    st.reorder_tab(&dragged, &target, place_after, cx);
                                });
                            }
                        },
                    ))
                    .child(inner)
                    .child(close_btn),
            );
        }

        // `+` New Tab button (also accepts drops to move a tab to the end)
        let last_closable_tab = closable_tabs.last().cloned();
        let mut new_tab_btn = div()
            .id("topbar-new-tab")
            .debug_selector(|| "topbar-new-tab".into())
            .group("topbar-new-tab")
            .flex()
            .size(px(28.))
            .flex_none()
            .items_center()
            .justify_center()
            .rounded(px(6.))
            .border_1()
            .border_color(Hsla::transparent_black())
            .cursor_pointer()
            .hover(move |s| s.bg(tab_hover_bg))
            .on_click(cx.listener(|this, _, _, cx| {
                this.state.update(cx, |st, cx| {
                    st.open_new_tab(cx);
                });
            }))
            .child(
                icon("plus", 14., theme.muted_foreground)
                    .group_hover("topbar-new-tab", move |s| s.text_color(hover_fg)),
            );
        if let Some(last_tab) = last_closable_tab {
            let last_for_over = last_tab.clone();
            new_tab_btn = new_tab_btn
                .drag_over::<DragTabPayload>(
                    move |style, payload: &DragTabPayload, _window, _cx| {
                        if payload.tab == last_for_over {
                            return style;
                        }
                        style.bg(drop_bg).border_color(drop_border).border_l_2()
                    },
                )
                .on_drop::<DragTabPayload>(cx.listener(
                    move |this, payload: &DragTabPayload, _window, cx| {
                        if payload.tab != last_tab {
                            let dragged = payload.tab.clone();
                            let target = last_tab.clone();
                            this.state.update(cx, |st, cx| {
                                st.reorder_tab(&dragged, &target, true, cx);
                            });
                        }
                    },
                ));
        }
        strip = strip.child(new_tab_btn);

        // The space after the tabs moves the window, as a browser's tab strip does. It keeps a
        // little room for that even when the tabs are squeezed.
        if draws_title_bar {
            strip = strip.child(
                window_drag_area("topbar-drag-area", &self.window_drag)
                    .debug_selector(|| "topbar-drag-area".into())
                    .flex_1()
                    .min_w(px(24.))
                    .h(px(32.)),
            );
        }

        strip
    }

    fn render_right_controls(
        &self,
        on_library: bool,
        right_open: bool,
        settings_active: bool,
        is_narrow: bool,
        win_caption_gap: bool,
        theme: &ThemeTokens,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        div()
            .id("topbar-right-controls")
            .debug_selector(|| "topbar-right-controls".into())
            .flex()
            .flex_none()
            .items_center()
            .gap(px(if is_narrow { 2. } else { 4. }))
            .when(win_caption_gap, |d| {
                d.mr(px(if is_narrow { 4. } else { 8. }))
            })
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

fn close_tab(st: &mut AppState, tab: &ActiveTab, cx: &mut Context<AppState>) {
    match tab {
        ActiveTab::Library => {}
        ActiveTab::Reader(id) => st.close_reader_tab(id, cx),
        ActiveTab::Note(id) => st.close_note_tab(id, cx),
        ActiveTab::NewTab(id) => st.close_new_tab(id, cx),
        ActiveTab::Settings => st.close_settings(cx),
    }
}

fn reader_tab_icon(content_type: &str) -> &'static str {
    if is_web_snapshot_content_type(content_type) {
        return "globe";
    }
    let ct = content_type.to_ascii_lowercase();
    if ct.contains("epub") {
        "book-open"
    } else if ct.contains("web") {
        "globe"
    } else if ct.starts_with("image/") {
        "image"
    } else {
        "file-text"
    }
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
