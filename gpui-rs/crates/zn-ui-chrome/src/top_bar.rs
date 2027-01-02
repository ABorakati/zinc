use std::cell::Cell;
use std::collections::HashSet;
use std::rc::Rc;

use gpui::{
    div, point, px, AnyView, App, AppContext, Bounds, Context, Entity, FontWeight, Hsla,
    InteractiveElement, IntoElement, KeyDownEvent, MouseButton, MouseDownEvent, ParentElement,
    Pixels, Point, Render, Role, SharedString, StatefulInteractiveElement, Styled, Toggled,
    Window,
};
use zn_ui_state::{
    ActiveDialog, ActiveTab, AppState, ChatInfo, Chats, LibraryTabInfo, MenuAction, NoteTabInfo, PopupMenuItem, ReaderTabInfo,
    SplitTabOrientation, TabSplitState, ViewMode,
};
use zn_i18n::{Arg, MsgId};
use zn_ui_theme::{
    DirExt, LogicalStyled, ThemeMode, ThemeTokens, TopChromePlatform, WhenExt, WindowDragState,
    MACOS_TRAFFIC_LIGHTS_INSET_PX, focus_ring_shadows, hot_call, icon, icon_button,
    is_context_menu_key, is_tab_key, is_web_snapshot_content_type, resolve_top_chrome, tf, tr,
    window_control_buttons, window_drag_area, windows_caption_buttons, with_alpha,
};

#[derive(Clone)]
pub struct DragTabPayload {
    pub tab: ActiveTab,
    pub title: SharedString,
    pub icon: &'static str,
    pub index: usize,
}

pub struct DragTabGhost {
    pub title: SharedString,
    pub icon: &'static str,
}

impl Render for DragTabGhost {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.global::<ThemeTokens>();
        div()
            .flex()
            .items_center()
            .gap(px(6.))
            .rounded(px(theme.radius_md))
            .border_1()
            .border_color(theme.primary_line)
            .bg(theme.popover)
            .px(px(10.))
            .py(px(5.))
            .shadow(theme.raised_shadow())
            .child(icon(self.icon, 14., theme.primary))
            .child(
                div()
                    .max_w(px(crate::grow(theme.scale, 200.)))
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

/// Height of the menu bar row and of the row with the tabs, before [`crate::grow`].
const MENU_BAR_H: f32 = 28.0;
const MAIN_ROW_H: f32 = 40.0;

/// How tall the top bar is at this `theme.scale`, for layout that must leave room for it.
pub fn top_bar_height(scale: f32, show_menubar: bool) -> f32 {
    let menu_bar = if show_menubar { MENU_BAR_H } else { 0.0 };
    crate::grow(scale, menu_bar + MAIN_ROW_H)
}

pub struct TopBarView {
    state: Entity<AppState>,
    /// Where the desktop does not draw a title bar (GNOME on Wayland), the empty parts of the top
    /// bar stand in for one.
    window_drag: WindowDragState,
    /// Where the Citation Manager button was drawn; its menu opens below it.
    cite_button: Rc<Cell<Bounds<Pixels>>>,
}

impl TopBarView {
    pub fn new(state: Entity<AppState>, cx: &mut Context<Self>) -> Self {
        let mut last_snapshot =
            TopBarObserveSnapshot::from_state(state.read(cx), cx.try_global::<ThemeTokens>());
        cx.observe(&state, move |_, st, cx| {
            let next =
                TopBarObserveSnapshot::from_state(st.read(cx), cx.try_global::<ThemeTokens>());
            if next != last_snapshot {
                last_snapshot = next;
                cx.notify();
            }
        })
        .detach();
        Self {
            state,
            window_drag: WindowDragState::default(),
            cite_button: Rc::default(),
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
            all_tabs,
            pinned_tabs,
            extra_library_tabs,
            active_library_tab_id,
            tab_split,
            library_visible,
            reader_tabs,
            note_tabs,
            chats,
            left_open,
            right_open,
            active_custom_titlebar,
            top_chrome_override,
            read_only_notice,
        ) = {
            let st = self.state.read(cx);
            (
                st.show_menubar,
                st.active_tab.clone(),
                st.all_tabs_in_order(),
                st.pinned_tabs.clone(),
                st.extra_library_tabs.clone(),
                st.active_library_tab_id.clone(),
                st.tab_split.clone(),
                st.is_tab_visible(&ActiveTab::Library),
                st.reader_tabs.clone(),
                st.note_tabs.clone(),
                st.chats.clone(),
                st.left_open,
                st.right_open,
                st.active_custom_titlebar,
                st.top_chrome_override,
                // The first-run page explains the state itself.
                (st.library_read_only
                    && !matches!(st.open_dialog, Some(ActiveDialog::FirstRun)))
                .then(|| {
                    st.library_read_only_reason
                        .clone()
                        .unwrap_or_else(|| tr(MsgId::TopBarReadOnly).to_string())
                }),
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
        let split_orientation = tab_split.as_ref().map(|s| s.orientation);
        let open_tabs = all_tabs.len() + extra_library_tabs.len();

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

        let root = root.child(
            div()
                .id("topbar-main-row")
                .debug_selector(|| "topbar-main-row".into())
                .flex()
                .flex_row_dir(theme.dir)
                .h(px(crate::grow(theme.scale, MAIN_ROW_H)))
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
                        .when(!library_visible, |d| d.opacity(0.3))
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
                                    if !library_visible {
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
                    &all_tabs,
                    &pinned_tabs,
                    &extra_library_tabs,
                    active_library_tab_id.as_deref(),
                    tab_split.as_ref(),
                    &reader_tabs,
                    &note_tabs,
                    &chats,
                    eff_w,
                    draws_title_bar,
                    &theme,
                    cx,
                ))
                // Right controls
                .child(self.render_cite_button(
                    // With many tabs or in a small window, the name gives way to them.
                    eff_w >= 1050.0 && (eff_w - 520.0) / 130.0 >= open_tabs as f32,
                    is_narrow,
                    &theme,
                    cx,
                ))
                .child(self.render_right_controls(
                    library_visible,
                    right_open,
                    active_tab == ActiveTab::Settings,
                    split_orientation,
                    is_narrow,
                    main_win_buttons,
                    &theme,
                    cx,
                ))
                .when(main_win_buttons, |row| {
                    let height = crate::grow(theme.scale, MAIN_ROW_H);
                    row.child(windows_caption_buttons(window, height, is_narrow, &theme))
                })
                .when(main_linux_buttons, |row| {
                    row.child(window_control_buttons(window, &theme))
                }),
        );

        root.children(read_only_notice.map(|text| read_only_banner(text, &theme)))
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
        const MENUS: &[(&str, MsgId)] = &[
            ("file", MsgId::MenuFile),
            ("edit", MsgId::MenuEdit),
            ("view", MsgId::MenuView),
            ("go", MsgId::MenuGo),
            ("tools", MsgId::MenuTools),
            ("help", MsgId::MenuHelp),
        ];

        let draws_title_bar = chrome != TopChromePlatform::NativeServer;
        let is_win = matches!(chrome, TopChromePlatform::Windows);
        let is_linux_csd = matches!(chrome, TopChromePlatform::LinuxClient);
        let hover_bg = with_alpha(theme.foreground, 0.05);
        let bar_h = crate::grow(theme.scale, MENU_BAR_H);
        let item_h = crate::grow(theme.scale, 24.0);
        let mut row = div()
            .id("topbar-menubar")
            .debug_selector(|| "topbar-menubar".into())
            .flex()
            .flex_row_dir(theme.dir)
            .when(is_win, |d| d.h(px(bar_h)).overflow_hidden())
            .when(!is_win, |d| d.flex_wrap().min_h(px(bar_h)))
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
                    .h(px(bar_h)),
            );
        }

        for &(menu_id, label_id) in MENUS {
            let label = tr(label_id);
            row = row.child(
                div()
                    .id(SharedString::from(format!("menubar-{menu_id}")))
                    .flex()
                    .h(px(item_h))
                    .flex_none()
                    .items_center()
                    .rounded(px(theme.radius_sm))
                    .px(px(8.))
                    .cursor_pointer()
                    .hover(move |s| s.bg(hover_bg))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, ev: &MouseDownEvent, _window, cx| {
                            let items = this.build_menubar_items(menu_id, cx);
                            let pos = point(ev.position.x, px(bar_h));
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
                    .h(px(if is_win { bar_h } else { item_h })),
            );
        }

        if is_win {
            row = row.child(windows_caption_buttons(window, bar_h, is_narrow, theme));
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
                        tr(MsgId::MenuNewWindow).as_ref(),
                        Some("layout"),
                        Some(&zn_ui_state::platform_keys("Ctrl+Alt+N")),
                        false,
                        false,
                        false,
                        MenuAction::NewWindow,
                    ),
                    menu_action(
                        tr(MsgId::MenuNewLibraryTab).as_ref(),
                        Some("library"),
                        None,
                        false,
                        false,
                        false,
                        MenuAction::NewLibraryTab(None),
                    ),
                    PopupMenuItem::Separator,
                    menu_action(
                        tr(MsgId::MenuNewJournalArticle).as_ref(),
                        Some("file-text"),
                        None,
                        false,
                        false,
                        false,
                        MenuAction::OpenNewItemDialog("journalArticle".into()),
                    ),
                    menu_action(
                        tr(MsgId::MenuNewBook).as_ref(),
                        Some("book"),
                        None,
                        false,
                        false,
                        false,
                        MenuAction::OpenNewItemDialog("book".into()),
                    ),
                    menu_action(
                        tr(MsgId::MenuNewWebPage).as_ref(),
                        Some("globe"),
                        None,
                        false,
                        false,
                        false,
                        MenuAction::OpenNewItemDialog("webpage".into()),
                    ),
                    menu_action(
                        tr(MsgId::MenuAddByIdentifier).as_ref(),
                        Some("wand-sparkles"),
                        add_id_sc.as_deref(),
                        false,
                        false,
                        false,
                        MenuAction::OpenAddByIdentifierDialog,
                    ),
                    PopupMenuItem::Separator,
                    menu_action(
                        tr(MsgId::MenuNewCollection).as_ref(),
                        Some("folder-plus"),
                        None,
                        false,
                        false,
                        false,
                        MenuAction::OpenNewCollectionDialog(None),
                    ),
                    PopupMenuItem::Separator,
                    menu_action(
                        tr(MsgId::MenuImportFull).as_ref(),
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
                    tr(MsgId::MenuOpenBibFile).as_ref(),
                    Some("file-text"),
                    None,
                    false,
                    false,
                    false,
                    MenuAction::OpenBibFile,
                ));
                items.extend([
                    menu_action(
                        tr(MsgId::MenuExportLibrary).as_ref(),
                        Some("download"),
                        None,
                        false,
                        false,
                        false,
                        MenuAction::OpenExportDialog,
                    ),
                    menu_action(
                        tr(MsgId::MenuScanDocCitations).as_ref(),
                        Some("file-text"),
                        None,
                        false,
                        false,
                        false,
                        MenuAction::OpenDocumentScanner,
                    ),
                    PopupMenuItem::Separator,
                    menu_action(
                        tr(MsgId::MenuFirstRunSetup).as_ref(),
                        Some("sparkles"),
                        None,
                        false,
                        false,
                        false,
                        MenuAction::OpenFirstRun,
                    ),
                    menu_action(
                        tr(MsgId::MenuSyncNow).as_ref(),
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
                let (undo_text, undo_disabled) = match st.undo_label() {
                    Some(lbl) if st.undo_stack.last_cannot_be_undone() => (
                        tf(MsgId::ToastCannotUndoLabel, &[("label", Arg::Text(&lbl))]).to_string(),
                        false,
                    ),
                    Some(lbl) => (
                        tf(MsgId::MenuUndoAction, &[("action", Arg::Text(&lbl))]).to_string(),
                        false,
                    ),
                    None => (tr(MsgId::MenuUndo).to_string(), true),
                };
                let (redo_text, redo_disabled) = match st.redo_label() {
                    Some(lbl) => (
                        tf(MsgId::MenuRedoAction, &[("action", Arg::Text(&lbl))]).to_string(),
                        false,
                    ),
                    None => (tr(MsgId::MenuRedo).to_string(), true),
                };
                let copy_cite_sc = shortcut_hint(&st, "library.copy_citation");
                let copy_bib_sc = shortcut_hint(&st, "library.copy_bibliography");
                let settings_sc = shortcut_hint(&st, "app.settings");
                vec![
                    menu_action(
                        &undo_text,
                        Some("rotate-ccw"),
                        Some(&zn_ui_state::platform_keys("Ctrl+Z")),
                        false,
                        false,
                        undo_disabled,
                        MenuAction::Undo,
                    ),
                    menu_action(
                        &redo_text,
                        Some("rotate-cw"),
                        Some(&zn_ui_state::platform_keys("Ctrl+Y")),
                        false,
                        false,
                        redo_disabled,
                        MenuAction::Redo,
                    ),
                    PopupMenuItem::Separator,
                    menu_action(
                        tr(MsgId::MenuCopyCitation).as_ref(),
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
                        tr(MsgId::MenuCopyBibliography).as_ref(),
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
                        tr(MsgId::MenuSettingsEllipsis).as_ref(),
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
                        tr(MsgId::MenuToggleLeftSidebar).as_ref(),
                        None,
                        left_sc.as_deref(),
                        st.left_open,
                        false,
                        false,
                        MenuAction::ToggleLeftSidebar,
                    ),
                    menu_action(
                        tr(MsgId::MenuToggleRightInspector).as_ref(),
                        None,
                        right_sc.as_deref(),
                        st.right_open,
                        false,
                        false,
                        MenuAction::ToggleRightPane,
                    ),
                    menu_action(
                        tr(MsgId::MenuMenuBar).as_ref(),
                        None,
                        menubar_sc.as_deref(),
                        st.show_menubar,
                        false,
                        false,
                        MenuAction::ToggleMenubar,
                    ),
                    PopupMenuItem::Separator,
                    menu_action(
                        tr(match st.view_mode {
                            ViewMode::Cards => MsgId::ListCustomiseCards,
                            ViewMode::Table => MsgId::MenuCustomiseClassic,
                        }),
                        Some("sliders-horizontal"),
                        None,
                        false,
                        false,
                        false,
                        MenuAction::ToggleCustomisePanel,
                    ),
                    PopupMenuItem::Separator,
                    menu_action(
                        tr(MsgId::MenuListView).as_ref(),
                        None,
                        None,
                        st.view_mode == ViewMode::Cards,
                        false,
                        false,
                        MenuAction::Noop,
                    ),
                    menu_action(
                        tr(MsgId::MenuClassicTable).as_ref(),
                        None,
                        None,
                        st.view_mode == ViewMode::Table,
                        false,
                        false,
                        MenuAction::Noop,
                    ),
                    PopupMenuItem::Separator,
                    PopupMenuItem::Heading(tr(MsgId::MenuThemeHeading).to_string()),
                    menu_action(
                        tr(MsgId::MenuThemeLight).as_ref(),
                        None,
                        None,
                        st.theme_mode == ThemeMode::Light,
                        false,
                        false,
                        MenuAction::SetThemeMode(ThemeMode::Light),
                    ),
                    menu_action(
                        tr(MsgId::MenuThemeDark).as_ref(),
                        None,
                        None,
                        st.theme_mode == ThemeMode::Dark,
                        false,
                        false,
                        MenuAction::SetThemeMode(ThemeMode::Dark),
                    ),
                    menu_action(
                        tr(MsgId::MenuThemeSystem).as_ref(),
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
                    tr(MsgId::TabLibrary).as_ref(),
                    Some("library"),
                    None,
                    false,
                    false,
                    false,
                    MenuAction::Noop,
                ),
                menu_action(
                    tr(MsgId::TabSettings).as_ref(),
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
                        tr(MsgId::MenuQuickCitePicker).as_ref(),
                        Some("quote"),
                        st.citation_manager_keys().as_deref(),
                        false,
                        false,
                        false,
                        MenuAction::OpenUniversalCitePicker,
                    ),
                    menu_action(
                        tr(MsgId::MenuScanDocCitations).as_ref(),
                        Some("file-text"),
                        None,
                        false,
                        false,
                        false,
                        MenuAction::OpenDocumentScanner,
                    ),
                    PopupMenuItem::Separator,
                    menu_action(
                        tr(MsgId::MenuFindDuplicates).as_ref(),
                        Some("copy"),
                        None,
                        false,
                        false,
                        false,
                        MenuAction::OpenDuplicateMerge,
                    ),
                    #[cfg(not(target_arch = "wasm32"))]
                    menu_action(
                        tr(MsgId::MenuFindReferenceUpdates).as_ref(),
                        Some("refresh-cw"),
                        None,
                        false,
                        false,
                        st.selected_keys.is_empty(),
                        MenuAction::FindReferenceUpdates(st.selected_keys.clone()),
                    ),
                    menu_action(
                        tr(MsgId::MenuManagePlugins).as_ref(),
                        Some("plug"),
                        None,
                        false,
                        false,
                        false,
                        MenuAction::OpenPluginManager,
                    ),
                    menu_action(
                        tr(MsgId::MenuAdvancedSearch).as_ref(),
                        Some("search"),
                        adv_search_sc.as_deref(),
                        false,
                        false,
                        false,
                        MenuAction::OpenSavedSearchBuilder,
                    ),
                    PopupMenuItem::Separator,
                    menu_action(
                        tr(MsgId::MenuSyncNow).as_ref(),
                        Some("refresh-cw"),
                        sync_sc.as_deref(),
                        false,
                        false,
                        false,
                        MenuAction::SyncNow,
                    ),
                    menu_action(
                        tr(MsgId::MenuSyncStatusConflicts).as_ref(),
                        Some("cloud"),
                        sync_status_sc.as_deref(),
                        false,
                        false,
                        false,
                        MenuAction::OpenSyncStatus,
                    ),
                    menu_action(
                        tr(MsgId::MenuZoteroAccount).as_ref(),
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
                #[cfg(not(target_arch = "wasm32"))]
                let plugin_menu = st.plugin_tools_menu_items();
                #[cfg(target_arch = "wasm32")]
                let plugin_menu: Vec<PopupMenuItem> = Vec::new();
                if !plugin_tools.is_empty() || !plugin_menu.is_empty() {
                    items.push(PopupMenuItem::Separator);
                    items.push(PopupMenuItem::Heading(tr(MsgId::MenuPluginsHeading).to_string()));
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
                    items.extend(plugin_menu);
                }

                items.push(PopupMenuItem::Separator);
                items.push(menu_action(
                    tr(MsgId::MenuEmptyTrash).as_ref(),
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
                        tr(MsgId::MenuKeyboardShortcutsEllipsis).as_ref(),
                        Some("keyboard"),
                        help_sc.as_deref(),
                        false,
                        false,
                        false,
                        MenuAction::OpenShortcutHelp,
                    ),
                    menu_action(
                        tr(MsgId::MenuWhatsNew).as_ref(),
                        Some("sparkles"),
                        None,
                        false,
                        false,
                        false,
                        MenuAction::OpenWhatsNew,
                    ),
                    menu_action(
                        tr(MsgId::MenuDiagnosticReport).as_ref(),
                        Some("activity"),
                        None,
                        false,
                        false,
                        false,
                        MenuAction::OpenDiagnosticReport,
                    ),
                    menu_action(
                        tr(MsgId::MenuCheckForUpdates).as_ref(),
                        Some("download"),
                        None,
                        false,
                        false,
                        false,
                        MenuAction::OpenSettingsSection("updates".into()),
                    ),
                    PopupMenuItem::Separator,
                    menu_action(
                        tr(MsgId::MenuFirstRunSetup).as_ref(),
                        Some("sparkles"),
                        None,
                        false,
                        false,
                        false,
                        MenuAction::OpenFirstRun,
                    ),
                    menu_action(
                        tr(MsgId::MenuSyncStatusConflicts).as_ref(),
                        Some("cloud"),
                        None,
                        false,
                        false,
                        false,
                        MenuAction::OpenSyncStatus,
                    ),
                    PopupMenuItem::Separator,
                    menu_action(
                        tr(MsgId::MenuAppearanceSettings).as_ref(),
                        Some("palette"),
                        None,
                        false,
                        false,
                        false,
                        MenuAction::OpenSettingsSection("appearance".into()),
                    ),
                    menu_action(
                        tr(MsgId::MenuCitationSettings).as_ref(),
                        Some("quote"),
                        None,
                        false,
                        false,
                        false,
                        MenuAction::OpenSettingsSection("cite".into()),
                    ),
                    menu_action(
                        tr(MsgId::MenuSyncSettings).as_ref(),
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
        all_tabs: &[ActiveTab],
        pinned_tabs: &HashSet<ActiveTab>,
        extra_library_tabs: &[LibraryTabInfo],
        active_library_tab_id: Option<&str>,
        tab_split: Option<&TabSplitState>,
        reader_tabs: &[ReaderTabInfo],
        note_tabs: &[NoteTabInfo],
        chats: &Chats,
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
        let extra_tabs = all_tabs.len().saturating_sub(1) + extra_library_tabs.len();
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
            .role(Role::TabList)
            .aria_label(tr(MsgId::ChromeOpenTabsAria))
            .flex()
            .flex_row_dir(theme.dir)
            .flex_1()
            .min_w_0()
            .overflow_hidden()
            .items_center()
            .gap(px(if narrow { 3. } else { 4. }))
            .py(px(4.))
            .pe(theme.dir, px(4.))
            .ps(theme.dir, px(2.));

        // All open tabs (including Library) in user-reordered order (drag-to-reorder enabled)
        for (target_index, tab) in all_tabs.iter().enumerate() {
            let (chip_id, inner_id, close_id, tab_icon, title, is_library, is_settings) = match tab
            {
                ActiveTab::Library => (
                    SharedString::from("topbar-tab-library"),
                    SharedString::from("topbar-library-tab"),
                    None,
                    "library",
                    tr(MsgId::TabLibrary),
                    true,
                    false,
                ),
                ActiveTab::Reader(id) => {
                    let info = reader_tabs.iter().find(|t| t.id == *id);
                    let tab_icon = info
                        .map(|t| reader_tab_icon(&t.content_type))
                        .unwrap_or("file-text");
                    let title: SharedString = info
                        .map(|t| t.title.trim())
                        .filter(|s| !s.is_empty())
                        .map(|s| SharedString::from(s.to_owned()))
                        .unwrap_or_else(|| tr(MsgId::SettingsSecReader));
                    (
                        SharedString::from(format!("topbar-tab-reader-{id}")),
                        SharedString::from(format!("topbar-reader-tab-{id}")),
                        Some(SharedString::from(format!("topbar-reader-close-{id}"))),
                        tab_icon,
                        title,
                        false,
                        false,
                    )
                }
                ActiveTab::Note(id) => {
                    let info = note_tabs.iter().find(|t| t.id == *id);
                    let title: SharedString = info
                        .map(|t| t.title.trim())
                        .filter(|s| !s.is_empty())
                        .map(|s| SharedString::from(s.to_owned()))
                        .unwrap_or_else(|| tr(MsgId::ChromeSwitcherUntitledNote));
                    (
                        SharedString::from(format!("topbar-tab-note-{id}")),
                        SharedString::from(format!("topbar-note-tab-{id}")),
                        Some(SharedString::from(format!("topbar-note-close-{id}"))),
                        "file-pen",
                        title,
                        false,
                        false,
                    )
                }
                ActiveTab::NewTab(id) => (
                    SharedString::from(format!("topbar-tab-new-{id}")),
                    SharedString::from(format!("topbar-new-tab-inner-{id}")),
                    Some(SharedString::from(format!("topbar-new-close-{id}"))),
                    "sparkles",
                    tr(MsgId::TabNewTab),
                    false,
                    false,
                ),
                ActiveTab::Settings => (
                    SharedString::from("topbar-settings-tab-chip"),
                    SharedString::from("topbar-settings-tab"),
                    Some(SharedString::from("topbar-settings-close")),
                    "settings",
                    tr(MsgId::TabSettings),
                    false,
                    true,
                ),
                ActiveTab::Chat(id) => {
                    let chat = chats.get(*id);
                    (
                        SharedString::from(format!("topbar-tab-chat-{id}")),
                        SharedString::from(format!("topbar-chat-tab-{id}")),
                        Some(SharedString::from(format!("topbar-chat-close-{id}"))),
                        chat.map_or("message-square-sparkle", ChatInfo::icon),
                        chat.map_or_else(|| tr(MsgId::ChatNewChat), ChatInfo::label),
                        false,
                        false,
                    )
                }
            };

            let is_pinned = pinned_tabs.contains(tab);
            let is_active = if is_library {
                active_tab == tab && active_library_tab_id.is_none()
            } else {
                active_tab == tab
            };
            let is_split_companion = !is_active
                && tab_split.is_some_and(|s| s.primary == *tab || s.secondary == *tab);
            let fg = if is_active || is_split_companion {
                theme.foreground
            } else {
                theme.muted_foreground
            };
            let pin_color = if is_active || is_split_companion {
                theme.primary
            } else {
                with_alpha(theme.muted_foreground, 0.75)
            };
            let chip_group = chip_id.clone();
            let chip_name = chip_id.to_string();
            let tab_a11y_label = title.clone();
            let tab_for_select = tab.clone();
            let tab_for_mid = tab.clone();
            let tab_for_close = tab.clone();
            let tab_for_menu = tab.clone();
            let tab_for_key = tab.clone();
            let target_for_drag_over = tab.clone();
            let target_for_drop = tab.clone();
            let tab_ring = focus_ring_shadows(theme);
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
                .items_center()
                .gap(px(if narrow && !is_library { 5. } else { 6. }))
                .cursor_pointer()
                .on_click(cx.listener(move |this, _, _, cx| {
                    let target = tab_for_select.clone();
                    this.state.update(cx, |st, cx| {
                        if target == ActiveTab::Library {
                            st.activate_library_tab(None, cx);
                        }
                        st.select_tab(target, cx);
                    });
                }));

            if is_library {
                inner = inner.px(px(if compact_library_tab { 8. } else { 12. }));
            } else {
                inner = inner
                    .min_w_0()
                    .flex_1()
                    .pl(px(if narrow { 8. } else { 12. }))
                    .pr(px(if is_pinned { 6. } else { 4. }));
                if !is_pinned {
                    inner = inner.on_mouse_down(
                        MouseButton::Middle,
                        cx.listener(move |this, _, _, cx| {
                            let target = tab_for_mid.clone();
                            this.state.update(cx, |st, cx| {
                                if !st.pinned_tabs.contains(&target) {
                                    close_tab(st, &target, cx);
                                }
                            });
                        }),
                    );
                }
            }

            let show_label = !(is_library && compact_library_tab);
            inner = inner.child(
                icon(tab_icon, 14., fg).when(!is_active && !is_split_companion, |el| {
                    el.group_hover(chip_group.clone(), move |s| s.text_color(hover_fg))
                }),
            );
            if show_label {
                let mut label = div()
                    .whitespace_nowrap()
                    .text_size(px(13. * theme.scale))
                    .font_weight(if is_active {
                        FontWeight::MEDIUM
                    } else {
                        FontWeight::NORMAL
                    })
                    .text_color(fg)
                    .when(!is_active && !is_split_companion, |d| {
                        d.group_hover(chip_group.clone(), move |s| s.text_color(hover_fg))
                    });
                if !is_library {
                    label = label.min_w_0().flex_1().overflow_hidden().text_ellipsis();
                }
                inner = inner.child(label.child(title));
            }
            if is_pinned && is_library {
                inner = inner.child(icon("pin", 11., pin_color));
            }
            if is_settings {
                inner = inner.debug_selector(|| "topbar-settings-tab".into());
            }

            let mut chip = div()
                .id(chip_id)
                .group(chip_group)
                .tab_index(0)
                .role(Role::Tab)
                .aria_label(tab_a11y_label)
                .aria_selected(is_active)
                .focus_visible(move |s| s.shadow(tab_ring))
                .flex()
                .h(px(crate::grow(theme.scale, 30.)))
                .items_center()
                .rounded(px(theme.radius_md))
                .border_1()
                .cursor_pointer()
                .when(is_library, |d| {
                    d.flex_none()
                        .debug_selector(|| "topbar-tab-library".into())
                })
                .when(!is_library, |d| {
                    d.min_w(px(56.))
                        .debug_selector(move || chip_name)
                        .max_w(px(tab_max_w))
                        .flex_shrink(1.0)
                        .overflow_hidden()
                        .pr(px(if is_pinned { 6. } else { 3. }))
                })
                .when(is_active, |d| {
                    d.bg(theme.background)
                        .border_color(theme.border)
                        .shadow(theme.sm_shadow())
                })
                .when(is_split_companion, |d| {
                    d.bg(theme.primary_soft).border_color(theme.primary_line)
                })
                .when(!is_active && !is_split_companion, |d| {
                    d.border_color(Hsla::transparent_black())
                        .hover(move |s| s.bg(tab_hover_bg))
                })
                .on_key_down(cx.listener(move |this, ev: &KeyDownEvent, window, cx| {
                    if let Some(reverse) = is_tab_key(&ev.keystroke) {
                        cx.stop_propagation();
                        if reverse {
                            window.focus_prev(cx);
                        } else {
                            window.focus_next(cx);
                        }
                        return;
                    }
                    if is_context_menu_key(&ev.keystroke) {
                        cx.stop_propagation();
                        let tab = tab_for_key.clone();
                        let pos = point(px(120.), px(42.));
                        this.state.update(cx, |st, cx| {
                            let items = build_tab_context_menu(st, &tab, cx);
                            st.open_popup_menu(pos, 224., items, cx);
                            if let Some(open) = st.open_menu.as_mut() {
                                open.highlight = open.items.iter().position(|it| {
                                    matches!(it, PopupMenuItem::Action { disabled: false, .. })
                                });
                            }
                            cx.notify();
                        });
                        return;
                    }
                    let mods = &ev.keystroke.modifiers;
                    if mods.control || mods.platform || mods.alt {
                        return;
                    }
                    match ev.keystroke.key.as_str() {
                        "enter" | "space" if !mods.shift => {
                            cx.stop_propagation();
                            let target = tab_for_key.clone();
                            this.state.update(cx, |st, cx| {
                                if target == ActiveTab::Library {
                                    st.activate_library_tab(None, cx);
                                }
                                st.select_tab(target, cx);
                            });
                        }
                        "left" | "right" | "home" | "end" if !mods.shift => {
                            cx.stop_propagation();
                            let cur = tab_for_key.clone();
                            let key = ev.keystroke.key.as_str();
                            this.state.update(cx, |st, cx| {
                                let order = st.all_tabs_in_order();
                                if order.is_empty() {
                                    return;
                                }
                                let next = match key {
                                    "home" => order.first().cloned(),
                                    "end" => order.last().cloned(),
                                    "left" => order
                                        .iter()
                                        .position(|t| *t == cur)
                                        .map(|i| order[(i + order.len() - 1) % order.len()].clone()),
                                    _ => order
                                        .iter()
                                        .position(|t| *t == cur)
                                        .map(|i| order[(i + 1) % order.len()].clone()),
                                };
                                if let Some(target) = next {
                                    if target == ActiveTab::Library {
                                        st.activate_library_tab(None, cx);
                                    }
                                    st.select_tab(target, cx);
                                }
                            });
                        }
                        _ => {}
                    }
                }))
                .on_mouse_down(
                    MouseButton::Right,
                    cx.listener(move |this, ev: &MouseDownEvent, _window, cx| {
                        cx.stop_propagation();
                        let tab = tab_for_menu.clone();
                        let pos = ev.position;
                        this.state.update(cx, |st, cx| {
                            let items = build_tab_context_menu(st, &tab, cx);
                            st.open_popup_menu(pos, 224., items, cx);
                        });
                    }),
                )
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
                .child(inner);

            if is_pinned && !is_library {
                chip = chip.child(
                    div()
                        .flex()
                        .size(px(18.))
                        .flex_none()
                        .items_center()
                        .justify_center()
                        .child(icon("pin", 11., pin_color)),
                );
            } else if let Some(close_id) = close_id {
                let mut close_btn = div()
                    .id(close_id)
                    .flex()
                    .size(px(22.))
                    .flex_none()
                    .items_center()
                    .justify_center()
                    .rounded(px(theme.radius_sm))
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
                chip = chip.child(close_btn);
            }

            strip = strip.child(chip);
        }

        // Extra Library tabs alongside the primary tab strip
        for lt in extra_library_tabs {
            let lt_id = lt.id.clone();
            let lt_title = if lt.title.trim().is_empty() {
                tr(MsgId::TabLibrary)
            } else {
                SharedString::from(lt.title.trim().to_owned())
            };
            let is_lt_active =
                *active_tab == ActiveTab::Library && active_library_tab_id == Some(lt_id.as_str());
            let fg = if is_lt_active {
                theme.foreground
            } else {
                theme.muted_foreground
            };
            let chip_id = SharedString::from(format!("topbar-libtab-{lt_id}"));
            let inner_id = SharedString::from(format!("topbar-libtab-inner-{lt_id}"));
            let close_id = SharedString::from(format!("topbar-libtab-close-{lt_id}"));
            let dbg_id = format!("topbar-libtab-{lt_id}");
            let chip_group = chip_id.clone();
            let id_for_select = lt_id.clone();
            let id_for_mid = lt_id.clone();
            let id_for_close = lt_id.clone();

            let inner = div()
                .id(inner_id)
                .flex()
                .h_full()
                .min_w_0()
                .flex_1()
                .items_center()
                .gap(px(if narrow { 5. } else { 6. }))
                .pl(px(if narrow { 8. } else { 10. }))
                .pr(px(4.))
                .cursor_pointer()
                .on_click(cx.listener(move |this, _, _, cx| {
                    let id = id_for_select.clone();
                    this.state.update(cx, |st, cx| {
                        st.activate_library_tab(Some(&id), cx);
                    });
                }))
                .on_mouse_down(
                    MouseButton::Middle,
                    cx.listener(move |this, _, _, cx| {
                        let id = id_for_mid.clone();
                        this.state.update(cx, |st, cx| {
                            st.close_library_tab(&id, cx);
                        });
                    }),
                )
                .child(icon("library", 14., fg).when(!is_lt_active, |el| {
                    el.group_hover(chip_group.clone(), move |s| s.text_color(hover_fg))
                }))
                .child(
                    div()
                        .min_w_0()
                        .flex_1()
                        .overflow_hidden()
                        .whitespace_nowrap()
                        .text_ellipsis()
                        .text_size(px(13. * theme.scale))
                        .font_weight(if is_lt_active {
                            FontWeight::MEDIUM
                        } else {
                            FontWeight::NORMAL
                        })
                        .text_color(fg)
                        .when(!is_lt_active, |d| {
                            d.group_hover(chip_group.clone(), move |s| s.text_color(hover_fg))
                        })
                        .child(lt_title),
                );

            let close_btn = div()
                .id(close_id)
                .flex()
                .size(px(22.))
                .flex_none()
                .items_center()
                .justify_center()
                .rounded(px(theme.radius_sm))
                .cursor_pointer()
                .hover(move |s| s.bg(close_hover_bg))
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .on_click(cx.listener(move |this, _, _, cx| {
                    let id = id_for_close.clone();
                    this.state.update(cx, |st, cx| {
                        st.close_library_tab(&id, cx);
                    });
                }))
                .child(icon("x", 12., theme.muted_foreground));

            let chip = div()
                .id(chip_id)
                .debug_selector(move || dbg_id.clone())
                .group(chip_group)
                .flex()
                .h(px(crate::grow(theme.scale, 30.)))
                .min_w(px(56.))
                .max_w(px(tab_max_w))
                .flex_shrink(1.0)
                .overflow_hidden()
                .items_center()
                .rounded(px(theme.radius_md))
                .border_1()
                .pr(px(3.))
                .cursor_pointer()
                .when(is_lt_active, |d| {
                    d.bg(theme.background)
                        .border_color(theme.border)
                        .shadow(theme.sm_shadow())
                })
                .when(!is_lt_active, |d| {
                    d.border_color(Hsla::transparent_black())
                        .hover(move |s| s.bg(tab_hover_bg))
                })
                .child(inner)
                .child(close_btn);

            strip = strip.child(chip);
        }

        // `+` New Tab button (also accepts drops to move any tab, including Library, to the end)
        let last_tab = all_tabs.last().cloned();
        let mut new_tab_btn = div()
            .id("topbar-new-tab")
            .debug_selector(|| "topbar-new-tab".into())
            .group("topbar-new-tab")
            .flex()
            .size(px(28.))
            .flex_none()
            .items_center()
            .justify_center()
            .rounded(px(theme.radius_md))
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
        if let Some(last_tab) = last_tab.clone() {
            // So does the space after the tabs.
            strip = strip.on_drop::<DragTabPayload>(cx.listener(
                move |this, payload: &DragTabPayload, _window, cx| {
                    this.state.update(cx, |st, cx| {
                        st.reorder_tab(&payload.tab, &last_tab, true, cx);
                    });
                },
            ));
        }
        if let Some(last_tab) = last_tab {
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

        // Searchable Tabs Switcher button
        let tabs_switcher_btn = div()
            .id("topbar-tabs-switcher")
            .debug_selector(|| "topbar-tabs-switcher".into())
            .group("topbar-tabs-switcher")
            .flex()
            .size(px(28.))
            .flex_none()
            .items_center()
            .justify_center()
            .rounded(px(theme.radius_md))
            .border_1()
            .border_color(Hsla::transparent_black())
            .cursor_pointer()
            .hover(move |s| s.bg(tab_hover_bg))
            .tooltip(topbar_tooltip(zn_ui_state::platform_keys(
                &tr(MsgId::TopBarSearchOpenTabsTip),
            )))
            .on_click(cx.listener(|this, _, _, cx| {
                this.state.update(cx, |st, cx| {
                    st.open_tabs_switcher(cx);
                });
            }))
            .child(
                icon("chevron-down", 14., theme.muted_foreground)
                    .group_hover("topbar-tabs-switcher", move |s| s.text_color(hover_fg)),
            );
        strip = strip.child(tabs_switcher_btn);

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

    /// The button that opens and closes the Citation Manager, and the arrow with other ways to
    /// open it.
    fn render_cite_button(
        &self,
        show_name: bool,
        is_narrow: bool,
        theme: &ThemeTokens,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let (open, keys) = {
            let st = self.state.read(cx);
            (st.is_citation_manager_open(), st.citation_manager_keys())
        };
        let (fg, icon_fg, bg, border) = if open {
            (theme.primary_deep, theme.primary_deep, theme.primary_tint, theme.primary_line)
        } else {
            (theme.foreground, theme.foreground, theme.background, theme.input)
        };
        let arrow_fg = if open { theme.primary_deep } else { theme.muted_foreground };
        let hover = if open { theme.primary_soft } else { theme.muted };
        let (ring, arrow_ring) = (focus_ring_shadows(theme), focus_ring_shadows(theme));
        let tip = match (open, keys) {
            (true, _) => tr(MsgId::TopBarCiteCloseTip),
            (false, Some(keys)) => tf(MsgId::TopBarCiteTipKeys, &[("keys", Arg::Ltr(&keys))]),
            (false, None) => tr(MsgId::TopBarCiteTip),
        };
        let bounds = self.cite_button.clone();
        let button = div()
            .id("topbar-cite")
            .debug_selector(|| "topbar-cite".into())
            .tab_index(0)
            .role(Role::Button)
            .aria_label(tr(MsgId::ChromeCiteManager))
            .aria_toggled(if open { Toggled::True } else { Toggled::False })
            .flex_row_dir(theme.dir)
            .h_full()
            .items_center()
            .gap(px(6.))
            .px(px(if is_narrow { 5. } else { 8. }))
            .cursor_pointer()
            .hover(move |s| s.bg(hover))
            .focus_visible(move |s| s.shadow(ring))
            .tooltip(topbar_tooltip(tip))
            .on_click(cx.listener(|this, _, _, cx| {
                this.state.update(cx, |st, cx| st.toggle_citation_manager(cx));
            }))
            .child(icon("quote", 14., icon_fg))
            .when(show_name, |d| {
                d.child(
                    div()
                        .debug_selector(|| "topbar-cite-name".into())
                        .text_size(px(12.5 * theme.scale))
                        .text_color(fg)
                        .whitespace_nowrap()
                        .child(tr(MsgId::ChromeCiteManager)),
                )
            });
        let arrow = div()
            .id("topbar-cite-menu")
            .debug_selector(|| "topbar-cite-menu".into())
            .tab_index(0)
            .role(Role::Button)
            .aria_label(tr(MsgId::TopBarCiteMenuAria))
            .flex()
            .h_full()
            .items_center()
            .px(px(5.))
            .border_s_1(theme.dir)
            .border_color(border)
            .cursor_pointer()
            .hover(move |s| s.bg(hover))
            .focus_visible(move |s| s.shadow(arrow_ring))
            .on_click(cx.listener(|this, _, _, cx| this.open_cite_menu(cx)))
            .child(icon("chevron-down", 12., arrow_fg));
        div()
            .flex_none()
            .on_children_prepainted(move |children, _, _| {
                if let Some(first) = children.first() {
                    bounds.set(*first);
                }
            })
            .mx(px(if is_narrow { 1. } else { 4. }))
            .child(
                div()
                    .debug_selector(|| "topbar-cite-group".into())
                    .flex_row_dir(theme.dir)
                    .h(px(crate::grow(theme.scale, 28.)))
                    .items_center()
                    .overflow_hidden()
                    .rounded(px(theme.radius_md))
                    .border_1()
                    .border_color(border)
                    .bg(bg)
                    // The arrow has no room in a very small window; a right click always works.
                    .on_mouse_down(
                        MouseButton::Right,
                        cx.listener(|this, _, _, cx| {
                            cx.stop_propagation();
                            this.open_cite_menu(cx);
                        }),
                    )
                    .child(button)
                    .when(!is_narrow, |d| d.child(arrow)),
            )
    }

    fn open_cite_menu(&self, cx: &mut Context<Self>) {
        const WIDTH: f32 = 290.;
        let bounds = self.cite_button.get();
        let rtl = cx.global::<ThemeTokens>().dir.is_rtl();
        let x = if rtl { bounds.right() - px(WIDTH) } else { bounds.left() };
        self.state.update(cx, |st, cx| {
            let items = cite_menu_items(st);
            st.open_popup_menu(point(x, bounds.bottom() + px(4.)), WIDTH, items, cx);
        });
    }

    #[allow(clippy::too_many_arguments)]
    fn render_right_controls(
        &self,
        library_visible: bool,
        right_open: bool,
        settings_active: bool,
        split_orientation: Option<SplitTabOrientation>,
        is_narrow: bool,
        win_caption_gap: bool,
        theme: &ThemeTokens,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let split_btn_size = if is_narrow { 24. } else { 28. };
        let split_icon_size = if is_narrow { 14. } else { 16. };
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
                    .when(!library_visible, |d| d.opacity(0.3))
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
                        .debug_selector(|| "topbar-right-toggle".into())
                        .on_click(cx.listener(move |this, _, _, cx| {
                            if !library_visible {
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
            // Split side by side
            .child(
                icon_button(
                    "topbar-split-vertical",
                    "columns-2",
                    split_btn_size,
                    split_icon_size,
                    split_orientation == Some(SplitTabOrientation::Vertical),
                    false,
                    theme,
                )
                .debug_selector(|| "topbar-split-vertical".into())
                .tooltip(topbar_tooltip(tr(MsgId::TopBarSplitSideBySide)))
                .on_click(cx.listener(|this, _, _, cx| {
                    this.state.update(cx, |st, cx| {
                        st.toggle_or_set_split(SplitTabOrientation::Vertical, None, cx);
                    });
                })),
            )
            // Split top & bottom
            .child(
                icon_button(
                    "topbar-split-horizontal",
                    "rows",
                    split_btn_size,
                    split_icon_size,
                    split_orientation == Some(SplitTabOrientation::Horizontal),
                    false,
                    theme,
                )
                .debug_selector(|| "topbar-split-horizontal".into())
                .tooltip(topbar_tooltip(tr(MsgId::TopBarSplitTopBottom)))
                .on_click(cx.listener(|this, _, _, cx| {
                    this.state.update(cx, |st, cx| {
                        st.toggle_or_set_split(SplitTabOrientation::Horizontal, None, cx);
                    });
                })),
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

#[derive(Clone, Debug, PartialEq, Eq)]
struct TopBarObserveSnapshot {
    show_menubar: bool,
    active_tab: ActiveTab,
    all_tabs: Vec<ActiveTab>,
    pinned_tabs: HashSet<ActiveTab>,
    extra_library_tabs: Vec<LibraryTabInfo>,
    active_library_tab_id: Option<String>,
    tab_split: Option<(SplitTabOrientation, ActiveTab, ActiveTab)>,
    library_visible: bool,
    reader_tabs: Vec<ReaderTabInfo>,
    note_tabs: Vec<NoteTabInfo>,
    chats: Chats,
    left_open: bool,
    right_open: bool,
    active_custom_titlebar: bool,
    top_chrome_override: Option<TopChromePlatform>,
    library_read_only: bool,
    library_read_only_reason: Option<String>,
    first_run_open: bool,
    cite_open: bool,
    cite_keys: Option<String>,
    theme_sig: u64,
}

impl TopBarObserveSnapshot {
    fn from_state(st: &AppState, theme: Option<&ThemeTokens>) -> Self {
        Self {
            show_menubar: st.show_menubar,
            active_tab: st.active_tab.clone(),
            all_tabs: st.all_tabs_in_order(),
            pinned_tabs: st.pinned_tabs.clone(),
            extra_library_tabs: st.extra_library_tabs.clone(),
            active_library_tab_id: st.active_library_tab_id.clone(),
            tab_split: st
                .tab_split
                .as_ref()
                .map(|s| (s.orientation, s.primary.clone(), s.secondary.clone())),
            library_visible: st.is_tab_visible(&ActiveTab::Library),
            reader_tabs: st.reader_tabs.clone(),
            note_tabs: st.note_tabs.clone(),
            chats: st.chats.clone(),
            left_open: st.left_open,
            right_open: st.right_open,
            active_custom_titlebar: st.active_custom_titlebar,
            top_chrome_override: st.top_chrome_override,
            library_read_only: st.library_read_only,
            library_read_only_reason: st.library_read_only_reason.clone(),
            first_run_open: matches!(st.open_dialog, Some(ActiveDialog::FirstRun)),
            cite_open: st.is_citation_manager_open(),
            cite_keys: st.citation_manager_keys(),
            theme_sig: crate::sidebar::hash_theme_sig(st, theme),
        }
    }
}

fn close_tab(st: &mut AppState, tab: &ActiveTab, cx: &mut Context<AppState>) {
    match tab {
        ActiveTab::Library => {}
        ActiveTab::Reader(id) => st.close_reader_tab(id, cx),
        ActiveTab::Note(id) => st.close_note_tab(id, cx),
        ActiveTab::NewTab(id) => st.close_new_tab(id, cx),
        ActiveTab::Settings => st.close_settings(cx),
        ActiveTab::Chat(id) => st.close_chat(*id, cx),
    }
}

/// Says why nothing in this library can be changed, under the top bar.
fn read_only_banner(text: String, theme: &ThemeTokens) -> impl IntoElement + use<> {
    let fg = theme.warning_foreground;
    div()
        .debug_selector(|| "read-only-banner".into())
        .flex()
        .flex_none()
        .w_full()
        .min_w_0()
        .items_center()
        .gap(px(8.))
        .px(px(12.))
        .py(px(7.))
        .border_b_1()
        .border_color(with_alpha(fg, 0.25))
        .bg(theme.warning)
        .child(icon("lock", 14., fg))
        .child(
            div()
                .flex_1()
                .min_w_0()
                .text_size(px(12. * theme.scale))
                .font_weight(FontWeight::MEDIUM)
                .text_color(fg)
                .child(text),
        )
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
    label: impl Into<SharedString>,
    icon_name: Option<&str>,
    shortcut: Option<&str>,
    checked: bool,
    danger: bool,
    disabled: bool,
    action: MenuAction,
) -> PopupMenuItem {
    PopupMenuItem::Action {
        label: label.into().to_string(),
        icon: icon_name.map(str::to_owned),
        shortcut: shortcut.map(str::to_owned),
        checked,
        danger,
        disabled,
        action,
    }
}

/// The menu of the Citation Manager button.
fn cite_menu_items(st: &AppState) -> Vec<PopupMenuItem> {
    let keys = st.citation_manager_keys();
    let selected = st.keys_to_cite().len();
    let mut items = vec![
        menu_action(
            tr(MsgId::TopBarCiteOpen),
            Some("quote"),
            keys.as_deref(),
            false,
            false,
            false,
            MenuAction::OpenUniversalCitePicker,
        ),
        menu_action(
            if selected > 1 {
                zn_ui_theme::tp(
                    MsgId::TopBarCiteOpenSelectedMany,
                    selected as i64,
                    &[("count", Arg::Int(selected as i64))],
                )
            } else {
                tr(MsgId::TopBarCiteOpenSelected)
            },
            Some("file-text"),
            None,
            false,
            false,
            selected == 0,
            MenuAction::OpenCitePickerWithSelection,
        ),
    ];
    // A browser tab has no edge of the screen to keep it at.
    if !cfg!(target_arch = "wasm32") {
        items.push(menu_action(
            tr(MsgId::TopBarCiteDock),
            Some("panel-right"),
            None,
            st.citation_manager_docked,
            false,
            false,
            MenuAction::ToggleCitationManagerDocked,
        ));
    }
    items.push(PopupMenuItem::Separator);
    items.push(menu_action(
        tr(MsgId::ChromeCiteManagerSettingsTip),
        Some("settings"),
        None,
        false,
        false,
        false,
        MenuAction::OpenSettingsSection("cite".into()),
    ));
    items
}

struct TopBarTooltip(SharedString);

impl Render for TopBarTooltip {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.global::<ThemeTokens>();
        div()
            .px(px(8.))
            .py(px(4.))
            .max_w(px(240.))
            .rounded(px(theme.radius_md))
            .border_1()
            .border_color(theme.border)
            .bg(theme.popover)
            .shadow(theme.sm_shadow())
            .font_family(theme.font_sans.clone())
            .text_size(px(11.5 * theme.scale))
            .text_color(theme.popover_foreground)
            .child(self.0.clone())
    }
}

fn build_tab_context_menu(
    st: &AppState,
    tab: &ActiveTab,
    #[cfg_attr(
        target_arch = "wasm32",
        allow(unused_variables, reason = "closed window stack is desktop-only")
    )]
    cx: &App,
) -> Vec<PopupMenuItem> {
    let tab_is_pinned = st.pinned_tabs.contains(tab);
    let mut items = vec![
        menu_action(
            if tab_is_pinned {
                tr(MsgId::TopBarTabUnpin)
            } else {
                tr(MsgId::TopBarTabPin)
            },
            Some(if tab_is_pinned { "pin-off" } else { "pin" }),
            None,
            false,
            false,
            false,
            MenuAction::TogglePinTab(tab.clone()),
        ),
        PopupMenuItem::Separator,
        menu_action(
            tr(MsgId::TopBarTabSplitSide),
            Some("columns-2"),
            None,
            false,
            false,
            false,
            MenuAction::SplitTabVertical(Some(tab.clone())),
        ),
        menu_action(
            tr(MsgId::TopBarTabSplitTopBottom),
            Some("rows"),
            None,
            false,
            false,
            false,
            MenuAction::SplitTabHorizontal(Some(tab.clone())),
        ),
    ];
    if st.tab_split.is_some() {
        items.push(PopupMenuItem::Separator);
        items.push(menu_action(
            tr(MsgId::TopBarTabSwapSplit),
            Some("arrow-left-right"),
            None,
            false,
            false,
            false,
            MenuAction::SwapSplitPanes,
        ));
        items.push(menu_action(
            tr(MsgId::TopBarTabCloseSplit),
            Some("x"),
            None,
            false,
            false,
            false,
            MenuAction::CloseTabSplit,
        ));
    }
    if let ActiveTab::Chat(id) = tab {
        items.push(PopupMenuItem::Separator);
        items.push(menu_action(
            tr(MsgId::ChatToSidebar),
            Some("panel-right"),
            None,
            false,
            false,
            false,
            MenuAction::MoveChatToSidebar(*id),
        ));
    }
    #[cfg(not(target_arch = "wasm32"))]
    let reopen_window = zn_ui_state::backend::closed_window_is_most_recent(st, cx);
    #[cfg(target_arch = "wasm32")]
    let reopen_window = false;
    if reopen_window || !st.closed_tab_history.is_empty() {
        items.push(PopupMenuItem::Separator);
        items.push(menu_action(
            tr(if reopen_window {
                MsgId::TopBarTabReopenClosedWindow
            } else {
                MsgId::TopBarTabReopenClosed
            }),
            Some("history"),
            Some(&zn_ui_state::platform_keys("Ctrl+Shift+T")),
            false,
            false,
            false,
            MenuAction::ReopenClosedTab,
        ));
    }
    if *tab != ActiveTab::Library && !tab_is_pinned {
        items.push(PopupMenuItem::Separator);
        items.push(menu_action(
            tr(MsgId::TopBarTabClose),
            Some("x"),
            None,
            false,
            false,
            false,
            MenuAction::CloseTab(tab.clone()),
        ));
    }
    items
}

pub(crate) fn topbar_tooltip(
    text: impl Into<SharedString>,
) -> impl Fn(&mut Window, &mut App) -> AnyView + 'static {
    let text = text.into();
    move |_window, cx| cx.new(|_| TopBarTooltip(text.clone())).into()
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::{size, Keystroke, TestAppContext};

    #[gpui::test]
    fn a_read_only_library_shows_a_banner_except_on_the_first_run_page(cx: &mut TestAppContext) {
        cx.update(|cx| cx.set_global(ThemeTokens::default()));
        let state = cx.new(|_| AppState::open(None, true).expect("demo library"));
        let (bar, vcx) = cx.add_window_view(|_, cx| TopBarView::new(state.clone(), cx));
        let mut shown_after = |change: fn(&mut AppState)| {
            state.update(vcx, |st, cx| {
                change(st);
                cx.notify();
            });
            vcx.run_until_parked();
            let view = bar.clone();
            vcx.draw(point(px(0.), px(0.)), size(px(1200.), px(200.)), move |_, _| {
                view.into_element()
            });
            vcx.debug_bounds("read-only-banner").is_some()
        };

        assert!(!shown_after(|_| {}));
        assert!(shown_after(|st| st.library_read_only = true));
        assert!(!shown_after(|st| st.open_dialog = Some(ActiveDialog::FirstRun)));
    }

    #[gpui::test]
    fn focused_tab_opens_context_menu_on_shift_f10(cx: &mut TestAppContext) {
        cx.update(|cx| cx.set_global(ThemeTokens::default()));
        let state = cx.new(|_| AppState::open(None, true).expect("demo library"));
        let (bar, vcx) = cx.add_window_view(|_, cx| TopBarView::new(state.clone(), cx));
        let draw = |vcx: &mut gpui::VisualTestContext| {
            let view = bar.clone();
            vcx.draw(point(px(0.), px(0.)), size(px(1200.), px(120.)), move |_, _| {
                view.into_element()
            });
        };

        draw(vcx);
        // Step through top bar tab stops until Shift+F10 opens the tab context menu.
        let mut opened = false;
        for _ in 0..16 {
            vcx.update(|window, cx| window.focus_next(cx));
            vcx.run_until_parked();
            draw(vcx);
            vcx.simulate_event(KeyDownEvent {
                keystroke: Keystroke::parse("shift-f10").unwrap(),
                is_held: false,
                prefer_character_input: false,
            });
            vcx.run_until_parked();
            if vcx.read(|cx| state.read(cx).open_menu.is_some()) {
                opened = true;
                break;
            }
        }
        assert!(opened, "Shift+F10 on a focused tab must open its menu");
        assert!(vcx.read(|cx| {
            state
                .read(cx)
                .open_menu
                .as_ref()
                .is_some_and(|m| m.highlight.is_some())
        }));
    }
}
