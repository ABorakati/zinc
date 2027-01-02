use std::collections::hash_map::DefaultHasher;
use std::collections::{HashMap, HashSet};
use std::hash::{Hash, Hasher};
use std::mem::discriminant;
use std::rc::Rc;

#[cfg(not(target_arch = "wasm32"))]
use gpui::ExternalPaths;
use gpui::{
    App, AppContext, ClickEvent, ClickTiming, Context, CursorStyle, Div, Entity, FocusHandle, Focusable, FontWeight,
    Hsla, InteractiveElement, IntoElement, KeyDownEvent, MouseButton, MouseDownEvent,
    MouseMoveEvent, MouseUpEvent, ParentElement, Pixels, Point, Render, Role, ScrollHandle,
    SharedString, Stateful, StatefulInteractiveElement, Styled, Window, div, point, px, relative,
};
use zn_ui_state::backend::zinc_link::copy_view_link_entry;
use zn_ui_state::{
    build_collection_rows, palette_hex, ActiveDialog, AppState, Collection,
    CollectionGroupKey, CollectionHeaderRow, CollectionItemRow, CollectionListRow,
    CollectionSortKey, CollectionStyleStore, CopyOptions, CopyTarget, DragCollectionPayload, DragItemsPayload,
    DragSidebarSectionPayload, Library, LibraryView, MenuAction, PopupMenuItem, SavedSearchInfo,
    SidebarSection, TagColor, TagCount,
};
use zn_i18n::MsgId;
use zn_ui_theme::{
    DirExt, ElasticScroll, LogicalStyled, ScrollEdges, ScrollInertia, TextInputEvent, ThemeTokens,
    WhenExt, ZnTextInput,
    bidi::{auto_bidi, is_rtl},
    collection_folder_color, count_badge, elastic_viewport_with_inertia, hot_call, icon,
    is_context_menu_key, is_tab_key, parse_hex_color, sidebar_glow_layer, tr, with_alpha,
};

use crate::top_bar::topbar_tooltip;

const TAG_LIMIT: usize = 500;

/// The menu of the Group Libraries heading, and of one group.
fn groups_menu(st: &AppState, library_id: Option<i64>) -> Vec<PopupMenuItem> {
    let group = st.libraries.iter().find(|lib| Some(lib.id) == library_id && lib.group_id.is_some());
    let any_hidden = st.libraries.iter().any(|lib| !lib.removed && st.is_group_hidden(lib));
    let entry = |label: String, icon: Option<&str>, checked, disabled, action| PopupMenuItem::Action {
        label,
        icon: icon.map(Into::into),
        shortcut: None,
        checked,
        danger: false,
        disabled,
        action,
    };
    let hide = group.map(|lib| {
        let (msg, icon) = if st.is_group_hidden(lib) {
            (MsgId::SidebarShowGroup, "eye")
        } else {
            (MsgId::SidebarHideGroup, "eye-off")
        };
        entry(tr(msg).to_string(), Some(icon), false, false, MenuAction::ToggleGroupHidden(lib.id))
    });
    // It can always be switched off, also when no group is hidden any more.
    let shown = st.show_hidden_groups;
    let show_hidden = entry(
        tr(MsgId::SidebarShowHiddenGroups).to_string(),
        None,
        shown,
        !shown && !any_hidden,
        MenuAction::ToggleShowHiddenGroups,
    );
    hide.into_iter().chain([show_hidden]).collect()
}

/// The right-click menu of a saved search.
fn saved_search_menu(k: String, nm: String) -> Vec<PopupMenuItem> {
    let mut menu = vec![
        PopupMenuItem::Action {
            label: tr(MsgId::SidebarEditSearch).to_string(),
            icon: Some("pencil".into()),
            shortcut: None,
            checked: false,
            danger: false,
            disabled: false,
            action: MenuAction::EditSavedSearch(k.clone()),
        },
        PopupMenuItem::Action {
            label: tr(MsgId::SidebarDuplicate).to_string(),
            icon: Some("copy".into()),
            shortcut: None,
            checked: false,
            danger: false,
            disabled: false,
            action: MenuAction::DuplicateSavedSearch(k.clone()),
        },
        PopupMenuItem::Action {
            label: tr(MsgId::SidebarRenameEllipsis).to_string(),
            icon: Some("pen-line".into()),
            shortcut: None,
            checked: false,
            danger: false,
            disabled: false,
            action: MenuAction::OpenRenameSavedSearchDialog {
                key: k.clone(),
                current: nm,
            },
        },
    ];
    menu.extend(copy_view_link_entry(LibraryView::SavedSearch(k.clone())));
    menu.push(PopupMenuItem::Separator);
    menu.push(PopupMenuItem::Action {
        label: tr(MsgId::CommonDelete).to_string(),
        icon: Some("trash-2".into()),
        shortcut: None,
        checked: false,
        danger: true,
        disabled: false,
        action: MenuAction::DeleteSavedSearch(k),
    });
    menu
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum SidebarNavTarget {
    Special(LibraryView),
    SavedSearch(String),
    Collection(String),
    GroupLibrary(i64),
}

pub struct SidebarView {
    state: Entity<AppState>,
    focus_handle: FocusHandle,
    tag_filter_input: Entity<ZnTextInput>,
    split_drag: Option<(f32, f32)>,
    /// Live collections/tags split fraction during a drag; committed to `AppState` on release.
    drag_collections_fraction: Option<f32>,
    /// Scroll position, kinetic inertia, and rubber-band stretch of the top pane (Library, Collections, ...).
    scroll: ScrollHandle,
    elastic: ElasticScroll,
    inertia: ScrollInertia,
    /// The same for the Tags pane.
    tags_scroll: ScrollHandle,
    tags_elastic: ElasticScroll,
    tags_inertia: ScrollInertia,
    /// Cached filtered/sorted top `TAG_LIMIT` tags so renders avoid cloning `st.tags`.
    tags_cache: Option<CachedVisibleTags>,
}

impl Focusable for SidebarView {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

struct DragSectionGhost(SharedString);

impl Render for DragSectionGhost {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.global::<ThemeTokens>();
        div()
            .rounded(px(theme.radius_md))
            .border_1()
            .border_color(theme.primary_line)
            .bg(theme.popover)
            .px(px(10.))
            .py(px(5.))
            .shadow(theme.raised_shadow())
            .text_size(px(10.5 * theme.scale))
            .font_weight(FontWeight::SEMIBOLD)
            .text_color(theme.popover_foreground)
            .child(self.0.clone())
    }
}

struct DragCollectionGhost {
    name: String,
}

impl Render for DragCollectionGhost {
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
            .child(icon("folder", 14., theme.primary))
            .child(
                div()
                    .text_size(px(12.5 * theme.scale))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(theme.popover_foreground)
                    .whitespace_nowrap()
                    .when(is_rtl(&self.name), |d| d.text_right())
                    .child(auto_bidi(&self.name)),
            )
    }
}

/// Lets items be dropped on a library, which copies them into it. The pointer shows a plus.
fn copies_items(row: Stateful<Div>, library_id: i64, theme: &ThemeTokens, cx: &mut Context<SidebarView>) -> Stateful<Div> {
    let (background, border) = (theme.primary_tint, theme.primary_line);
    row.drag_over::<DragItemsPayload>(move |style, _, _, _| style.bg(background).border_color(border))
        .on_drag_move::<DragItemsPayload>(|ev, window, cx| {
            if ev.bounds.contains(&ev.event.position) {
                cx.set_active_drag_cursor_style(CursorStyle::DragCopy, window);
            }
        })
        .on_drop::<DragItemsPayload>(cx.listener(move |this, payload: &DragItemsPayload, _, cx| {
            let target = CopyTarget { library_id, collection: None };
            this.state.update(cx, |st, cx| {
                st.copy_items_to_library(payload.keys.clone(), target, CopyOptions::default(), cx);
            });
        }))
}

impl SidebarView {
    pub fn new(state: Entity<AppState>, cx: &mut Context<Self>) -> Self {
        let mut last_snapshot =
            SidebarObserveSnapshot::from_state(state.read(cx), cx.try_global::<ThemeTokens>());
        cx.observe(&state, move |_, st, cx| {
            let next =
                SidebarObserveSnapshot::from_state(st.read(cx), cx.try_global::<ThemeTokens>());
            // Not only while `left_open` is set: a narrow window shows the sidebar without it.
            if next != last_snapshot {
                last_snapshot = next;
                cx.notify();
            }
        })
        .detach();

        let tag_filter_input = cx.new(|cx| {
            ZnTextInput::new(tr(MsgId::SidebarFilterTagsPlaceholder), cx)
                .with_transparent_bg()
                .with_font_size(12.5)
        });

        let tag_input_for_locale = tag_filter_input.clone();
        let mut last_tag_locale_gen = zn_i18n::active_generation();
        cx.observe(&state, move |_this, _st, cx| {
            let cur_gen = zn_i18n::active_generation();
            if cur_gen != last_tag_locale_gen {
                last_tag_locale_gen = cur_gen;
                tag_input_for_locale.update(cx, |inp, cx| {
                    inp.set_placeholder(tr(MsgId::SidebarFilterTagsPlaceholder), cx);
                });
            }
        })
        .detach();

        cx.subscribe(
            &tag_filter_input,
            |this, _input, event: &TextInputEvent, cx| {
                hot_call(|| match event {
                    TextInputEvent::Changed(text) => {
                        this.state.update(cx, |st, cx| {
                            st.tag_search_query = text.clone();
                            cx.notify();
                        });
                    }
                    TextInputEvent::Cancel => {
                        this.tag_filter_input
                            .update(cx, |inp, cx| inp.set_text("", cx));
                        this.state.update(cx, |st, cx| {
                            st.tag_search_query.clear();
                            cx.notify();
                        });
                    }
                    TextInputEvent::Submit(_) => {}
                })
            },
        )
        .detach();

        let focus_handle = cx.focus_handle();

        Self {
            state,
            focus_handle,
            tag_filter_input,
            split_drag: None,
            drag_collections_fraction: None,
            scroll: ScrollHandle::new(),
            elastic: ElasticScroll::new(),
            inertia: ScrollInertia::new(),
            tags_scroll: ScrollHandle::new(),
            tags_elastic: ElasticScroll::new(),
            tags_inertia: ScrollInertia::new(),
            tags_cache: None,
        }
    }

    fn build_nav_targets(&self, st: &AppState) -> Vec<SidebarNavTarget> {
        let mut targets = Vec::new();
        for section in &st.sidebar_section_order {
            match section {
                SidebarSection::Library if st.library_section_open => {
                    targets.push(SidebarNavTarget::Special(LibraryView::MyLibrary));
                    targets.push(SidebarNavTarget::Special(LibraryView::Unfiled));
                    targets.push(SidebarNavTarget::Special(LibraryView::Publications));
                    targets.push(SidebarNavTarget::Special(LibraryView::Trash));
                    targets.push(SidebarNavTarget::Special(LibraryView::Duplicates));
                }
                SidebarSection::SavedSearches if st.searches_section_open => {
                    for s in &st.saved_searches {
                        targets.push(SidebarNavTarget::SavedSearch(s.key.clone()));
                    }
                }
                SidebarSection::Collections if st.collections_section_open => {
                    let rows = build_collection_rows(
                        &st.collections,
                        &st.collection_styles,
                        &st.expanded_collections,
                    );
                    // A pinned collection has a second row at the top. Only one of the two may be a
                    // step, or Down from the row above the tree one jumps back up and never passes it.
                    let in_tree: HashSet<&str> = rows
                        .iter()
                        .filter_map(|row| match row {
                            CollectionListRow::Item(item) if !item.pinned_copy => {
                                Some(item.col.key.as_str())
                            }
                            _ => None,
                        })
                        .collect();
                    for row in &rows {
                        if let CollectionListRow::Item(item) = row
                            && !(item.pinned_copy && in_tree.contains(item.col.key.as_str()))
                        {
                            targets.push(SidebarNavTarget::Collection(item.col.key.clone()));
                        }
                    }
                }
                SidebarSection::GroupLibraries if st.groups_section_open && st.libraries.len() > 1 => {
                    targets.extend(st.shown_groups().map(|lib| SidebarNavTarget::GroupLibrary(lib.id)));
                }
                _ => {}
            }
        }
        targets
    }

    fn current_nav_target(st: &AppState) -> SidebarNavTarget {
        match &st.view {
            LibraryView::SavedSearch(k) => SidebarNavTarget::SavedSearch(k.clone()),
            LibraryView::Collection(k) => SidebarNavTarget::Collection(k.clone()),
            LibraryView::MyLibrary if st.library_id != 1 => {
                SidebarNavTarget::GroupLibrary(st.library_id)
            }
            other => SidebarNavTarget::Special(other.clone()),
        }
    }

    fn on_key_down(&mut self, ev: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(reverse) = is_tab_key(&ev.keystroke) {
            cx.stop_propagation();
            if reverse {
                window.focus_prev(cx);
            } else {
                window.focus_next(cx);
            }
            return;
        }
        if self
            .tag_filter_input
            .read(cx)
            .focus_handle(cx)
            .is_focused(window)
        {
            return;
        }
        {
            let st = self.state.read(cx);
            if st.open_dialog.is_some() || st.open_menu.is_some() {
                return;
            }
        }
        if is_context_menu_key(&ev.keystroke) {
            cx.stop_propagation();
            self.open_context_menu_for_selected_row(window, cx);
            return;
        }

        let mods = &ev.keystroke.modifiers;
        if (mods.control || mods.platform) && !mods.alt {
            if !mods.shift && ev.keystroke.key.eq_ignore_ascii_case("a") {
                cx.stop_propagation();
                self.state.update(cx, |st, cx| {
                    let parent_key = match &st.view {
                        LibraryView::Collection(k) => st
                            .collections
                            .iter()
                            .find(|c| c.key == *k)
                            .and_then(|c| c.parent_key.clone()),
                        _ => None,
                    };
                    st.select_all_views_in_parent(st.library_id, parent_key.as_deref(), cx);
                });
            }
            return;
        }
        if mods.alt {
            return;
        }

        if self.handle_tree_key(ev.keystroke.key.as_str(), mods.shift, cx) {
            cx.stop_propagation();
        }
    }

    /// The keys of the library and collection tree, as `docs/user-guide/library.md` lists them.
    /// Returns `true` when the sidebar took the key.
    fn handle_tree_key(&mut self, key: &str, shift: bool, cx: &mut Context<Self>) -> bool {
        match key {
            "up" | "down" | "home" | "end" => {
                let target = {
                    let st = self.state.read(cx);
                    let targets = self.build_nav_targets(st);
                    match key {
                        "home" => targets.first().cloned(),
                        "end" => targets.last().cloned(),
                        _ => step_nav_target(
                            &targets,
                            &Self::current_nav_target(st),
                            if key == "up" { -1 } else { 1 },
                        ),
                    }
                };
                let Some(target) = target else {
                    return false;
                };
                self.show_nav_target(target, cx);
                true
            }
            "left" | "right" => {
                let expand = matches!(
                    cx.global::<ThemeTokens>().dir.horizontal_nav(key),
                    Some(zn_ui_theme::LogicalStep::Forward)
                );
                self.step_tree(expand, cx)
            }
            // `=` is the same key as `+` without Shift.
            "+" | "=" => {
                self.state.update(cx, |st, cx| {
                    st.expanded_collections
                        .extend(st.collections.iter().filter_map(|c| c.parent_key.clone()));
                    cx.notify();
                });
                true
            }
            "-" => {
                self.state.update(cx, |st, cx| {
                    st.expanded_collections.clear();
                    cx.notify();
                });
                true
            }
            "f2" if !shift => self.act_on_selected_row(false, cx),
            // Mac keyboards send "backspace" for their Delete key.
            "delete" | "backspace" if !shift => self.act_on_selected_row(true, cx),
            _ => false,
        }
    }

    fn show_nav_target(&mut self, target: SidebarNavTarget, cx: &mut Context<Self>) {
        self.state.update(cx, |st, cx| match target {
            SidebarNavTarget::Special(view) => {
                if st.library_id != 1 {
                    st.switch_library(1, view, cx);
                } else {
                    st.set_view(view, cx);
                }
            }
            SidebarNavTarget::SavedSearch(key) => {
                st.set_view(LibraryView::SavedSearch(key), cx);
            }
            SidebarNavTarget::Collection(key) => {
                st.set_view(LibraryView::Collection(key), cx);
            }
            SidebarNavTarget::GroupLibrary(lib_id) => {
                st.switch_library(lib_id, LibraryView::MyLibrary, cx);
            }
        });
    }

    /// Right opens a closed collection, then moves to its first subcollection. Left closes an
    /// open one, otherwise moves to the parent.
    fn step_tree(&mut self, right: bool, cx: &mut Context<Self>) -> bool {
        let st = self.state.read(cx);
        let LibraryView::Collection(key) = &st.view else {
            return false;
        };
        let has_children = st
            .collections
            .iter()
            .any(|c| c.parent_key.as_deref() == Some(key.as_str()));
        let open = has_children && st.expanded_collections.contains(key);
        if has_children && right != open {
            let key = key.clone();
            self.state.update(cx, |st, cx| {
                if right {
                    st.expanded_collections.insert(key);
                } else {
                    st.expanded_collections.remove(&key);
                }
                cx.notify();
            });
            return true;
        }
        let target = if !right {
            st.collections
                .iter()
                .find(|c| c.key == *key)
                .and_then(|c| c.parent_key.clone())
        } else if open {
            build_collection_rows(
                &st.collections,
                &st.collection_styles,
                &st.expanded_collections,
            )
            .into_iter()
            .find_map(|row| match row {
                CollectionListRow::Item(item)
                    if !item.pinned_copy && item.col.parent_key.as_ref() == Some(key) =>
                {
                    Some(item.col.key)
                }
                _ => None,
            })
        } else {
            None
        };
        if let Some(target) = target {
            self.show_nav_target(SidebarNavTarget::Collection(target), cx);
        }
        true
    }

    /// Keyboard context menu (`Shift+F10` / `Menu` key) for the currently selected sidebar row.
    fn open_context_menu_for_selected_row(&mut self, window: &Window, cx: &mut Context<Self>) {
        let vp = window.viewport_size();
        let pos = point(
            px(160.),
            px((f32::from(vp.height) * 0.28).clamp(96., 320.)),
        );
        self.state.update(cx, |st, cx| {
            let (width, items) = match st.view.clone() {
                LibraryView::Trash => (
                    180.,
                    vec![PopupMenuItem::Action {
                        label: tr(MsgId::MenuEmptyTrash).to_string(),
                        icon: Some("trash-2".into()),
                        shortcut: None,
                        checked: false,
                        danger: true,
                        disabled: false,
                        action: MenuAction::ConfirmEmptyTrash,
                    }],
                ),
                LibraryView::MyLibrary if st.library_id != 1 => (190., groups_menu(st, Some(st.library_id))),
                LibraryView::SavedSearch(k) => {
                    let Some(search) = st.saved_searches.iter().find(|s| s.key == k) else {
                        return;
                    };
                    let nm = search.name.clone();
                    (
                        190.,
                        saved_search_menu(k, nm),
                    )
                }
                LibraryView::Collection(k) => {
                    let Some(col) = st.collections.iter().find(|c| c.key == k).cloned() else {
                        return;
                    };
                    let is_pinned = st.collection_styles.is_pinned(&k);
                    let is_nested = col.parent_key.is_some();
                    let library_id = st.library_id;
                    let n = col.name;
                    let mut menu = vec![
                        PopupMenuItem::Action {
                            label: tr(MsgId::SidebarOpenInNewTab).to_string(),
                            icon: Some("library".into()),
                            shortcut: None,
                            checked: false,
                            danger: false,
                            disabled: false,
                            action: MenuAction::NewLibraryTab(Some((
                                library_id,
                                LibraryView::Collection(k.clone()),
                            ))),
                        },
                        PopupMenuItem::Separator,
                        PopupMenuItem::Action {
                            label: if is_pinned {
                    tr(MsgId::SidebarUnpin).to_string()
                } else {
                    tr(MsgId::SidebarPinToTop).to_string()
                },
                            icon: Some(if is_pinned { "pin-off" } else { "pin" }.into()),
                            shortcut: None,
                            checked: false,
                            danger: false,
                            disabled: false,
                            action: MenuAction::TogglePinCollection(k.clone()),
                        },
                        PopupMenuItem::Action {
                            label: tr(MsgId::SidebarNewSubcollection).to_string(),
                            icon: Some("folder-plus".into()),
                            shortcut: None,
                            checked: false,
                            danger: false,
                            disabled: false,
                            action: MenuAction::OpenNewCollectionDialog(Some(k.clone())),
                        },
                        PopupMenuItem::Action {
                            label: tr(MsgId::SidebarRenameEllipsis).to_string(),
                            icon: Some("pencil".into()),
                            shortcut: None,
                            checked: false,
                            danger: false,
                            disabled: false,
                            action: MenuAction::OpenRenameCollectionDialog {
                                key: k.clone(),
                                current: n.clone(),
                            },
                        },
                        PopupMenuItem::Action {
                            label: tr(MsgId::SidebarExportCollection).to_string(),
                            icon: Some("download".into()),
                            shortcut: None,
                            checked: false,
                            danger: false,
                            disabled: false,
                            action: MenuAction::ExportCollection {
                                key: k.clone(),
                                name: n.clone(),
                            },
                        },
                    ];
                    menu.extend(copy_view_link_entry(LibraryView::Collection(k.clone())));
                    if is_nested {
                        menu.push(PopupMenuItem::Action {
                            label: tr(MsgId::SidebarMoveToTopLevel).to_string(),
                            icon: Some("corner-left-up".into()),
                            shortcut: None,
                            checked: false,
                            danger: false,
                            disabled: false,
                            action: MenuAction::MoveCollectionToTopLevel(k.clone()),
                        });
                    }
                    menu.push(PopupMenuItem::Separator);
                    menu.push(PopupMenuItem::Action {
                        label: tr(MsgId::SidebarDeleteCollection).to_string(),
                        icon: Some("trash-2".into()),
                        shortcut: None,
                        checked: false,
                        danger: true,
                        disabled: false,
                        action: MenuAction::ConfirmDeleteCollection {
                            key: k.clone(),
                            name: n.clone(),
                        },
                    });
                    menu.push(PopupMenuItem::Action {
                        label: tr(MsgId::SidebarDeleteCollectionAndItems).to_string(),
                        icon: Some("trash-2".into()),
                        shortcut: None,
                        checked: false,
                        danger: true,
                        disabled: false,
                        action: MenuAction::ConfirmDeleteCollectionAndItems {
                            key: k.clone(),
                            name: n,
                        },
                    });
                    #[cfg(not(target_arch = "wasm32"))]
                    menu.extend(
                        st.plugin_collection_menu_items(library_id, &LibraryView::Collection(k)),
                    );
                    (225., menu)
                }
                LibraryView::MyLibrary => (
                    190.,
                    vec![
                        PopupMenuItem::Action {
                            label: tr(MsgId::MenuNewCollection).to_string(),
                            icon: Some("folder-plus".into()),
                            shortcut: None,
                            checked: false,
                            danger: false,
                            disabled: false,
                            action: MenuAction::OpenNewCollectionDialog(None),
                        },
                        PopupMenuItem::Action {
                            label: tr(MsgId::MenuNewSavedSearch).to_string(),
                            icon: Some("search".into()),
                            shortcut: None,
                            checked: false,
                            danger: false,
                            disabled: false,
                            action: MenuAction::OpenSavedSearchBuilder,
                        },
                    ],
                ),
                _ => return,
            };
            st.open_popup_menu(pos, width, items, cx);
            if let Some(open) = st.open_menu.as_mut() {
                open.highlight = open
                    .items
                    .iter()
                    .position(|it| matches!(it, PopupMenuItem::Action { disabled: false, .. }));
            }
            cx.notify();
        });
    }

    /// F2 (rename) and Delete on the selected collection or saved search. Both send the action
    /// of the row's context menu, so the keyboard asks the same questions as the mouse.
    fn act_on_selected_row(&mut self, delete: bool, cx: &mut Context<Self>) -> bool {
        let st = self.state.read(cx);
        if st.selected_views.len() >= 2 {
            return false;
        }
        let action = match &st.view {
            LibraryView::Collection(key) => {
                let Some(col) = st.collections.iter().find(|c| c.key == *key) else {
                    return false;
                };
                let (key, name) = (col.key.clone(), col.name.clone());
                if delete {
                    MenuAction::ConfirmDeleteCollection { key, name }
                } else {
                    MenuAction::OpenRenameCollectionDialog { key, current: name }
                }
            }
            LibraryView::SavedSearch(key) => {
                let Some(search) = st.saved_searches.iter().find(|s| s.key == *key) else {
                    return false;
                };
                if delete {
                    MenuAction::DeleteSavedSearch(search.key.clone())
                } else {
                    MenuAction::OpenRenameSavedSearchDialog {
                        key: search.key.clone(),
                        current: search.name.clone(),
                    }
                }
            }
            _ => return false,
        };
        self.state
            .update(cx, |st, cx| st.run_menu_action(action, cx));
        true
    }

    fn on_split_move(&mut self, ev: &MouseMoveEvent, window: &mut Window, cx: &mut Context<Self>) {
        let Some((start_y, start_frac)) = self.split_drag else {
            return;
        };
        let avail_h = (f32::from(window.viewport_size().height) - 64.0).max(240.0);
        let dy = f32::from(ev.position.y) - start_y;
        let next = (start_frac + dy / avail_h).clamp(0.25, 0.80);
        let prev = self
            .drag_collections_fraction
            .unwrap_or_else(|| self.state.read(cx).collections_fraction);
        if (next - prev).abs() <= f32::EPSILON {
            return;
        }
        self.drag_collections_fraction = Some(next);
        cx.notify();
    }

    fn on_split_end(&mut self, _: &MouseUpEvent, _: &mut Window, cx: &mut Context<Self>) {
        let ended = self.split_drag.take().is_some();
        if let Some(next) = self.drag_collections_fraction.take() {
            let prev = self.state.read(cx).collections_fraction;
            if (next - prev).abs() > f32::EPSILON {
                self.state.update(cx, |st, cx| {
                    st.collections_fraction = next;
                    cx.notify();
                });
            }
        }
        if ended {
            cx.notify();
        }
    }

    fn render_inner(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let theme = cx.global::<ThemeTokens>().clone();
        let elastic_on = self.state.read(cx).elastic_scrolling;
        self.inertia
            .frame_handle(&self.scroll, Some((&self.elastic, elastic_on)), window, cx);
        self.tags_inertia.frame_handle(
            &self.tags_scroll,
            Some((&self.tags_elastic, elastic_on)),
            window,
            cx,
        );
        let stretch = self.elastic.frame(elastic_on, window, cx);
        let tags_stretch = self.tags_elastic.frame(elastic_on, window, cx);

        let (snap, has_visible_tags, total_filtered_tags, shown_tags) = {
            let st = self.state.read(cx);
            let (has_vis, total_filt, shown) = if st.tags_section_open {
                let query_lower = st.tag_search_query.trim().to_ascii_lowercase();
                let key = TagsCacheKey::from_state(st, query_lower);
                let cache_hit = self.tags_cache.as_ref().is_some_and(|c| c.key == key);
                if !cache_hit {
                    let (has_vis, total_filt, shown) =
                        compute_visible_tags_top(st, &key.query_lower);
                    self.tags_cache = Some(CachedVisibleTags {
                        key,
                        has_visible_tags: has_vis,
                        total_filtered: total_filt,
                        shown,
                    });
                }
                let cached = self.tags_cache.as_ref().expect("tags_cache populated");
                (
                    cached.has_visible_tags,
                    cached.total_filtered,
                    Rc::clone(&cached.shown),
                )
            } else {
                (false, 0, Rc::from([]))
            };
            let snap = SidebarSnapshot {
                library_id: st.library_id,
                view: st.view.clone(),
                selected_views: st.selected_views.clone(),
                section_order: st.shown_sidebar_sections(),
                library_section_open: st.library_section_open,
                collections_section_open: st.collections_section_open,
                searches_section_open: st.searches_section_open,
                groups_section_open: st.groups_section_open,
                tags_section_open: st.tags_section_open,
                tags_loading: st.tags_loading,
                collections_fraction: self
                    .drag_collections_fraction
                    .unwrap_or(st.collections_fraction),
                show_auto_tags: st.show_auto_tags,
                duplicate_count: st.duplicate_count,
                saved_searches: st.saved_searches.clone(),
                collections: st.collections.clone(),
                expanded_collections: st.expanded_collections.clone(),
                collection_styles: st.collection_styles.clone(),
                tag_colors: st.tag_colors.clone(),
                tag_filter: st.tag_filter.clone(),
                tag_search_query: st.tag_search_query.clone(),
            };
            (snap, has_vis, total_filt, shown)
        };

        let group_libs: Vec<(Library, bool)> = {
            let st = self.state.read(cx);
            st.shown_groups().map(|lib| (lib.clone(), st.is_group_hidden(lib))).collect()
        };

        let collection_rows = build_collection_rows(
            &snap.collections,
            &snap.collection_styles,
            &snap.expanded_collections,
        );

        let mut scroll_content = div()
            .id("sidebar-scroll")
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .w_full()
            .overflow_y_scroll()
            .track_scroll(&self.scroll)
            .pr(px(4.))
            .pb(px(4.));

        for (place, section) in snap.section_order.iter().copied().enumerate() {
            let content = match section {
                SidebarSection::Library => self.render_library_section(&snap, &theme, cx),
                // Always visible so users can create saved searches with +.
                SidebarSection::SavedSearches => {
                    self.render_saved_searches_section(&snap, &theme, cx)
                }
                SidebarSection::Collections => {
                    self.render_collections_section(&snap, &collection_rows, &theme, cx)
                }
                SidebarSection::GroupLibraries => {
                    self.render_group_libraries_section(&group_libs, &snap, &theme, cx)
                }
            };
            let gap = match section {
                _ if place == 0 => 0.,
                SidebarSection::SavedSearches => 12.,
                _ => 16.,
            };
            let bar = theme.primary;
            let order = snap.section_order.clone();
            scroll_content = scroll_content.child(
                content
                    .pt(px(gap))
                    // A bar on the side where the dragged section will land.
                    .drag_over::<DragSidebarSectionPayload>(move |style, dragged, _window, _cx| {
                        match order.iter().position(|s| *s == dragged.0) {
                            Some(from) if from > place => style.border_t_2().border_color(bar),
                            Some(from) if from < place => style.border_b_2().border_color(bar),
                            _ => style,
                        }
                    })
                    .on_drop::<DragSidebarSectionPayload>(cx.listener(
                        move |this, dragged: &DragSidebarSectionPayload, _window, cx| {
                            this.move_section(dragged.0, section, cx);
                        },
                    )),
            );
        }
        // The space below the sections: a heading dropped there goes last.
        if let Some(last) = snap.section_order.last().copied() {
            let bar = theme.primary;
            scroll_content = scroll_content.child(
                div()
                    .debug_selector(|| "sidebar-below-sections".into())
                    .flex_1()
                    .drag_over::<DragSidebarSectionPayload>(move |style, _, _window, _cx| {
                        style.border_t_2().border_color(bar)
                    })
                    .on_drop::<DragSidebarSectionPayload>(cx.listener(
                        move |this, dragged: &DragSidebarSectionPayload, _window, cx| {
                            this.move_section(dragged.0, last, cx);
                        },
                    )),
            );
        }

        let tags_fraction = (1.0 - snap.collections_fraction).clamp(0.20, 0.75);
        let handle_hover = theme.primary;
        let is_dragging_split = self.split_drag.is_some();

        // No card frame: like the old app the sidebar sits flush on the window background; the
        // gap between panes is the split handle in the library row.
        let mut root = div()
            .id("sidebar-root")
            .role(Role::Tree)
            .aria_label(tr(MsgId::SidebarLibrariesAndCollectionsAria))
            .min_w_0()
            .flex()
            .flex_col()
            .h_full()
            .w_full()
            .min_h_0()
            .overflow_hidden()
            .px(px(10.))
            .pt(px(6.))
            .pb(px(4.))
            .font_family(theme.font_sans.clone())
            .track_focus(&self.focus_handle)
            .on_key_down(cx.listener(Self::on_key_down))
            .on_mouse_move(cx.listener(Self::on_split_move))
            // The plus of `copies_items` goes away when the pointer leaves the library.
            .on_drag_move::<DragItemsPayload>(|_, window, cx| {
                if cx.active_drag_cursor_style() == Some(CursorStyle::DragCopy) {
                    cx.set_active_drag_cursor_style(CursorStyle::PointingHand, window);
                }
            })
            .on_mouse_up(MouseButton::Left, cx.listener(Self::on_split_end))
            .on_mouse_up_out(MouseButton::Left, cx.listener(Self::on_split_end));

        if snap.selected_views.len() >= 2 {
            root = root.child(self.render_multi_select_bar(snap.selected_views.len(), &theme, cx));
        }

        root
            // Top scrollable pane (Library + Saved Searches + Collections + Groups)
            .child(elastic_viewport_with_inertia(
                &self.elastic,
                &self.inertia,
                stretch,
                {
                    let scroll = self.scroll.clone();
                    move || ScrollEdges::of_handle(&scroll)
                },
                scroll_content,
            ))
            // Draggable 12px split handle between Collections and Tags
            .child(
                div()
                    .id("sidebar-split-handle")
                    .flex()
                    .h(px(12.))
                    .w_full()
                    .flex_none()
                    .items_center()
                    .justify_center()
                    .cursor_row_resize()
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, ev: &MouseDownEvent, _window, cx| {
                            let cur_frac = this
                                .drag_collections_fraction
                                .unwrap_or_else(|| this.state.read(cx).collections_fraction);
                            this.split_drag = Some((f32::from(ev.position.y), cur_frac));
                            this.drag_collections_fraction = None;
                            cx.notify();
                        }),
                    )
                    .child(
                        div()
                            .w(px(36.))
                            .h(px(3.))
                            .rounded_full()
                            .bg(if is_dragging_split {
                                handle_hover
                            } else {
                                theme.border_soft
                            }),
                    ),
            )
            // Bottom TAGS pane
            .child(self.render_tags_pane(
                &snap,
                has_visible_tags,
                total_filtered_tags,
                &shown_tags,
                tags_fraction,
                tags_stretch,
                &theme,
                cx,
            ))
    }

    fn render_multi_select_bar(
        &self,
        count: usize,
        theme: &ThemeTokens,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let hover_bg = with_alpha(theme.foreground, 0.08);
        div()
            .id("sidebar-multi-select-bar")
            .debug_selector(|| "sidebar-multi-select-bar".into())
            .flex()
            .flex_none()
            .items_center()
            .justify_between()
            .gap(px(6.))
            .w_full()
            .min_h(px(26.))
            .mb(px(6.))
            .px(px(8.))
            .py(px(3.))
            .rounded(px(theme.radius_md))
            .bg(theme.primary_tint)
            .border_1()
            .border_color(theme.primary_line)
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(5.))
                    .min_w_0()
                    .child(icon("layers", 13., theme.primary))
                    .child(
                        div()
                            .text_size(px(12. * theme.scale))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(theme.primary_deep)
                            .whitespace_nowrap()
                            .child(zn_ui_theme::tf(
                        MsgId::SidebarSelectedCount,
                        &[("count", zn_i18n::Arg::Int(count as i64))],
                    )),
                    ),
            )
            .child(
                div()
                    .id("sidebar-multi-select-clear")
                    .debug_selector(|| "sidebar-multi-select-clear".into())
                    .flex()
                    .flex_none()
                    .items_center()
                    .rounded(px(theme.radius_md))
                    .px(px(6.))
                    .py(px(2.))
                    .text_size(px(11.5 * theme.scale))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(theme.primary_deep)
                    .cursor_pointer()
                    .hover(move |s| s.bg(hover_bg))
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.state.update(cx, |st, cx| {
                            st.clear_multi_view_selection(cx);
                        });
                    }))
                    .child(tr(MsgId::ListClear)),
            )
    }

    fn toggle_section(&mut self, section: SidebarSection, cx: &mut Context<Self>) {
        self.state.update(cx, |st, cx| {
            let open = match section {
                SidebarSection::Library => &mut st.library_section_open,
                SidebarSection::SavedSearches => &mut st.searches_section_open,
                SidebarSection::Collections => &mut st.collections_section_open,
                SidebarSection::GroupLibraries => &mut st.groups_section_open,
            };
            *open = !*open;
            st.save_prefs_now();
            cx.notify();
        });
        cx.notify();
    }

    /// The heading of a section that can be dragged to another place in the sidebar.
    fn movable_section_header(
        &self,
        section: SidebarSection,
        open: bool,
        action: Option<gpui::AnyElement>,
        theme: &ThemeTokens,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let (id, label) = match section {
            SidebarSection::Library => ("sidebar-hdr-library", tr(MsgId::SidebarHdrLibrary)),
            SidebarSection::SavedSearches => (
                "sidebar-hdr-searches",
                tr(MsgId::SidebarHdrSavedSearches),
            ),
            SidebarSection::Collections => {
                ("sidebar-hdr-collections", tr(MsgId::SidebarHdrCollections))
            }
            SidebarSection::GroupLibraries => (
                "sidebar-hdr-groups",
                tr(MsgId::SidebarHdrGroupLibraries),
            ),
        };
        let ghost_label = label.clone();
        let toggle = cx.listener(move |this, _: &ClickEvent, _, cx| this.toggle_section(section, cx));
        section_header(id, label, None, open, action, theme, toggle)
            .debug_selector(move || id.to_owned())
            .when(section == SidebarSection::GroupLibraries, |d| {
                d.on_mouse_down(MouseButton::Right, cx.listener(|this, ev: &MouseDownEvent, _, cx| {
                    this.state.update(cx, |st, cx| st.open_popup_menu(ev.position, 190., groups_menu(st, None), cx));
                }))
            })
            .on_drag(DragSidebarSectionPayload(section), move |_, _pos, _window, cx| {
                cx.new(|_| DragSectionGhost(ghost_label.clone()))
            })
            .on_drop::<DragSidebarSectionPayload>(cx.listener(
                move |this, dragged: &DragSidebarSectionPayload, _window, cx| {
                    // A click during which the pointer moved a little arrives as a drag.
                    if dragged.0 == section {
                        this.toggle_section(section, cx);
                    } else {
                        this.move_section(dragged.0, section, cx);
                    }
                },
            ))
    }

    fn move_section(&self, section: SidebarSection, target: SidebarSection, cx: &mut Context<Self>) {
        self.state.update(cx, |st, cx| st.move_sidebar_section(section, target, cx));
    }

    fn render_library_section(
        &self,
        snap: &SidebarSnapshot,
        theme: &ThemeTokens,
        cx: &mut Context<Self>,
    ) -> Div {
        let mut sec = div().flex().flex_col().w_full();

        sec = sec.child(self.movable_section_header(
            SidebarSection::Library,
            snap.library_section_open,
            None,
            theme,
            cx,
        ));

        if snap.library_section_open {
            sec = sec
                .child(self.render_special_row(
                    "nav-my-library",
                    tr(MsgId::SidebarMyLibrary),
                    "library",
                    snap.is_view_selected(1, &LibraryView::MyLibrary),
                    None,
                    LibraryView::MyLibrary,
                    false,
                    theme,
                    cx,
                ))
                .child(self.render_special_row(
                    "nav-unfiled",
                    tr(MsgId::SidebarUnfiled),
                    "inbox",
                    snap.is_view_selected(1, &LibraryView::Unfiled),
                    None,
                    LibraryView::Unfiled,
                    false,
                    theme,
                    cx,
                ))
                .child(self.render_special_row(
                    "nav-publications",
                    tr(MsgId::SidebarMyPublications),
                    "book-user",
                    snap.is_view_selected(1, &LibraryView::Publications),
                    None,
                    LibraryView::Publications,
                    false,
                    theme,
                    cx,
                ))
                .child(self.render_special_row(
                    "nav-trash",
                    tr(MsgId::SidebarTrash),
                    "trash-2",
                    snap.is_view_selected(1, &LibraryView::Trash),
                    None,
                    LibraryView::Trash,
                    true,
                    theme,
                    cx,
                ))
                .child(self.render_special_row(
                    "nav-duplicates",
                    tr(MsgId::SidebarDuplicateItems),
                    "copy",
                    snap.is_view_selected(1, &LibraryView::Duplicates),
                    (snap.duplicate_count > 0).then_some(snap.duplicate_count),
                    LibraryView::Duplicates,
                    false,
                    theme,
                    cx,
                ));
        }

        sec
    }

    #[allow(clippy::too_many_arguments)]
    fn render_special_row(
        &self,
        id: &'static str,
        label: SharedString,
        icon_name: &'static str,
        selected: bool,
        count: Option<i64>,
        target_view: LibraryView,
        is_trash: bool,
        theme: &ThemeTokens,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let hover_bg = with_alpha(theme.foreground, 0.05);
        let icon_color = if selected {
            theme.primary
        } else {
            theme.muted_foreground
        };
        let label_color = if selected {
            theme.primary_deep
        } else {
            with_alpha(theme.foreground, 0.9)
        };

        // Several rows can be selected, but only one is where the keyboard is.
        let active = selected && self.state.read(cx).view == target_view;
        let takes_copies = target_view == LibraryView::MyLibrary && self.state.read(cx).can_copy_to(1);

        let mut row = div()
            .id(id)
            .debug_selector(move || id.into())
            .role(Role::TreeItem)
            .aria_label(label.clone())
            .aria_selected(selected)
            .when(active, |d| d.aria_active_descendant())
            .flex()
            .flex_row_dir(theme.dir)
            .min_h(px(28.))
            .mb(px(1.))
            .w_full()
            .items_center()
            .gap(px(4.))
            .rounded(px(theme.radius_md))
            .border_1()
            .ps(theme.dir, px(24.))
            .pe(theme.dir, px(8.))
            .cursor_pointer()
            .when(selected, |d| {
                d.bg(theme.background)
                    .border_color(theme.pill_ring_color())
                    .shadow(theme.pill_shadow())
            })
            .when(!selected, |d| {
                d.border_color(Hsla::transparent_black())
                    .hover(move |s| s.bg(hover_bg))
            })
            .click_timing(ClickTiming::Press)
            .on_click(cx.listener(move |this, ev: &ClickEvent, window, cx| {
                let mods = ev.modifiers();
                let ctrl = mods.control || mods.platform;
                let shift = mods.shift;
                let view = target_view.clone();
                this.state.update(cx, |st, cx| {
                    if ctrl {
                        st.toggle_select_view(1, view, cx);
                    } else if shift {
                        if st.library_id == 1 {
                            if st.view == view {
                                st.set_view(view, cx);
                            } else {
                                let ordered = [
                                    LibraryView::MyLibrary,
                                    LibraryView::Unfiled,
                                    LibraryView::Publications,
                                    LibraryView::Trash,
                                    LibraryView::Duplicates,
                                ];
                                let anchor = st.view.clone();
                                st.range_select_views(1, anchor, view, &ordered, cx);
                            }
                        } else {
                            st.toggle_select_view(1, view, cx);
                        }
                    } else if st.library_id != 1 {
                        st.switch_library(1, view, cx);
                    } else {
                        st.set_view(view, cx);
                    }
                });
                window.focus(&this.focus_handle, cx);
            }))
            .child(sidebar_glow_layer(theme, 8.))
            .child(icon(icon_name, 16., icon_color))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .overflow_hidden()
                    .whitespace_nowrap()
                    .text_ellipsis()
                    .text_size(px(13. * theme.scale))
                    .font_weight(if selected {
                        FontWeight::SEMIBOLD
                    } else {
                        FontWeight::NORMAL
                    })
                    .text_color(label_color)
                    .text_start(theme.dir)
                    .child(label),
            );

        if let Some(n) = count {
            row = row.child(count_badge(n, theme));
        }

        if takes_copies {
            row = copies_items(row, 1, theme, cx);
        }

        if is_trash {
            row = row.on_mouse_down(
                MouseButton::Right,
                cx.listener(|this, ev: &MouseDownEvent, _window, cx| {
                    let pos = ev.position;
                    this.state.update(cx, |st, cx| {
                        st.open_popup_menu(
                            pos,
                            180.,
                            vec![PopupMenuItem::Action {
                                label: tr(MsgId::MenuEmptyTrash).to_string(),
                                icon: Some("trash-2".into()),
                                shortcut: None,
                                checked: false,
                                danger: true,
                                disabled: false,
                                action: MenuAction::ConfirmEmptyTrash,
                            }],
                            cx,
                        );
                    });
                }),
            );
        }

        row
    }

    fn render_saved_searches_section(
        &self,
        snap: &SidebarSnapshot,
        theme: &ThemeTokens,
        cx: &mut Context<Self>,
    ) -> Div {
        let searches = &snap.saved_searches;
        let hover_bg = with_alpha(theme.foreground, 0.05);
        let accent = theme.accent;
        let mut sec = div().flex().flex_col().w_full();

        let add_search_btn = div()
            .id("sidebar-new-saved-search-btn")
            .flex()
            .size(px(24.))
            .flex_none()
            .items_center()
            .justify_center()
            .rounded(px(theme.radius_md))
            .cursor_pointer()
            .hover(move |s| s.bg(accent))
            .tooltip(topbar_tooltip(tr(MsgId::SidebarNewSavedSearchTip)))
            .on_click(cx.listener(|this, _, _, cx| {
                this.state.update(cx, |st, cx| {
                    st.run_menu_action(MenuAction::OpenSavedSearchBuilderForSave, cx);
                });
            }))
            .child(icon("plus", 15., theme.muted_foreground))
            .into_any_element();

        sec = sec.child(self.movable_section_header(
            SidebarSection::SavedSearches,
            snap.searches_section_open,
            Some(add_search_btn),
            theme,
            cx,
        ));

        if snap.searches_section_open {
            if searches.is_empty() {
                sec = sec.child(
                    div()
                        .pl(px(24.))
                        .py(px(4.))
                        .text_size(px(12. * theme.scale))
                        .text_color(theme.muted_foreground)
                        .child(tr(MsgId::SidebarNoSavedSearches)),
                );
            }
            let ordered_searches: Rc<[LibraryView]> = searches
                .iter()
                .map(|s| LibraryView::SavedSearch(s.key.clone()))
                .collect::<Vec<_>>()
                .into();
            for (idx, s) in searches.iter().enumerate() {
                let selected = snap
                    .is_view_selected(snap.library_id, &LibraryView::SavedSearch(s.key.clone()));
                let icon_color = if selected {
                    theme.primary
                } else {
                    theme.muted_foreground
                };
                let label_color = if selected {
                    theme.primary_deep
                } else {
                    with_alpha(theme.foreground, 0.9)
                };
                let key_click = s.key.clone();
                let ordered_for_click = Rc::clone(&ordered_searches);
                let key_menu = s.key.clone();
                let name_menu = s.name.clone();

                sec = sec.child(
                    div()
                        .id(("saved-search", idx))
                        .debug_selector(move || format!("saved-search-row-{idx}"))
                        .flex()
                        .min_h(px(28.))
                        .mb(px(1.))
                        .w_full()
                        .items_center()
                        .gap(px(6.))
                        .rounded(px(theme.radius_md))
                        .border_1()
                        .pl(px(24.))
                        .pr(px(8.))
                        .cursor_pointer()
                        .when(selected, |d| {
                            d.bg(theme.background)
                                .border_color(theme.pill_ring_color())
                                .shadow(theme.pill_shadow())
                        })
                        .when(!selected, |d| {
                            d.border_color(Hsla::transparent_black())
                                .hover(move |s| s.bg(hover_bg))
                        })
                        .click_timing(ClickTiming::Press)
                        .on_click(cx.listener(move |this, ev: &ClickEvent, window, cx| {
                            let mods = ev.modifiers();
                            let ctrl = mods.control || mods.platform;
                            let shift = mods.shift;
                            let target = LibraryView::SavedSearch(key_click.clone());
                            let ordered = Rc::clone(&ordered_for_click);
                            this.state.update(cx, |st, cx| {
                                if ctrl {
                                    let lib_id = st.library_id;
                                    st.toggle_select_view(lib_id, target, cx);
                                } else if shift {
                                    let lib_id = st.library_id;
                                    if st.view == target {
                                        st.set_view(target, cx);
                                    } else {
                                        let anchor = st.view.clone();
                                        st.range_select_views(lib_id, anchor, target, &ordered, cx);
                                    }
                                } else {
                                    st.set_view(target, cx);
                                }
                            });
                            window.focus(&this.focus_handle, cx);
                        }))
                        .on_mouse_down(
                            MouseButton::Right,
                            cx.listener(move |this, ev: &MouseDownEvent, _window, cx| {
                                let pos = ev.position;
                                let k = key_menu.clone();
                                let nm = name_menu.clone();
                                this.state.update(cx, |st, cx| {
                                    st.open_popup_menu(
                                        pos,
                                        190.,
                                        saved_search_menu(k, nm),
                                        cx,
                                    );
                                });
                            }),
                        )
                        .child(sidebar_glow_layer(theme, 8.))
                        .child(icon("search", 14., icon_color))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .overflow_hidden()
                                .whitespace_nowrap()
                                .text_ellipsis()
                                .text_size(px(13. * theme.scale))
                                .font_weight(if selected {
                                    FontWeight::SEMIBOLD
                                } else {
                                    FontWeight::NORMAL
                                })
                                .text_color(label_color)
                                .when(is_rtl(&s.name), |d| d.text_right())
                                .child(auto_bidi(&s.name)),
                        ),
                );
            }
        }

        sec
    }

    fn render_collections_section(
        &self,
        snap: &SidebarSnapshot,
        rows: &[CollectionListRow],
        theme: &ThemeTokens,
        cx: &mut Context<Self>,
    ) -> Div {
        let accent = theme.accent;
        let current_sort = snap.collection_styles.sort;
        let current_group = snap.collection_styles.group;
        let sort_active = current_sort != CollectionSortKey::NameAsc;
        let group_active = current_group != CollectionGroupKey::None;
        let drop_bg = theme.primary_tint;
        let drop_border = theme.primary_line;

        let sort_btn = div()
            .id("sidebar-col-sort-btn")
            .flex()
            .size(px(24.))
            .flex_none()
            .items_center()
            .justify_center()
            .rounded(px(theme.radius_md))
            .cursor_pointer()
            .hover(move |s| s.bg(accent))
            .tooltip(topbar_tooltip(tr(MsgId::SidebarSortCollections)))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, ev: &MouseDownEvent, _window, cx| {
                    let pos = ev.position;
                    let mut items = vec![PopupMenuItem::Heading(tr(MsgId::SidebarSortCollections).to_string())];
                    for &k in CollectionSortKey::ALL {
                        items.push(PopupMenuItem::Action {
                            label: k.label_tr().to_string(),
                            icon: None,
                            shortcut: None,
                            checked: current_sort == k,
                            danger: false,
                            disabled: false,
                            action: MenuAction::SetCollectionSort(k),
                        });
                    }
                    this.state.update(cx, |st, cx| {
                        st.open_popup_menu(pos, 190., items, cx);
                    });
                }),
            )
            .child(icon(
                "arrow-up-down",
                13.,
                if sort_active {
                    theme.primary
                } else {
                    theme.muted_foreground
                },
            ));

        let group_btn = div()
            .id("sidebar-col-group-btn")
            .flex()
            .size(px(24.))
            .flex_none()
            .items_center()
            .justify_center()
            .rounded(px(theme.radius_md))
            .cursor_pointer()
            .hover(move |s| s.bg(accent))
            .tooltip(topbar_tooltip(tr(MsgId::SidebarGroupCollections)))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, ev: &MouseDownEvent, _window, cx| {
                    let pos = ev.position;
                    let mut items = vec![PopupMenuItem::Heading(tr(MsgId::SidebarGroupCollections).to_string())];
                    for &g in CollectionGroupKey::ALL {
                        items.push(PopupMenuItem::Action {
                            label: g.label_tr().to_string(),
                            icon: None,
                            shortcut: None,
                            checked: current_group == g,
                            danger: false,
                            disabled: false,
                            action: MenuAction::SetCollectionGroup(g),
                        });
                    }
                    items.push(PopupMenuItem::Separator);
                    items.push(PopupMenuItem::Action {
                        label: tr(MsgId::SidebarNewSection).to_string(),
                        icon: Some("folder-plus".into()),
                        shortcut: None,
                        checked: false,
                        danger: false,
                        disabled: false,
                        action: MenuAction::OpenNewCollectionSectionDialog(None),
                    });
                    this.state.update(cx, |st, cx| {
                        st.open_popup_menu(pos, 190., items, cx);
                    });
                }),
            )
            .child(icon(
                "layers",
                13.,
                if group_active {
                    theme.primary
                } else {
                    theme.muted_foreground
                },
            ));

        let add_btn = div()
            .id("sidebar-new-collection-btn")
            .flex()
            .size(px(24.))
            .flex_none()
            .items_center()
            .justify_center()
            .rounded(px(theme.radius_md))
            .cursor_pointer()
            .hover(move |s| s.bg(accent))
            .tooltip(topbar_tooltip(tr(MsgId::SidebarNewCollectionTip)))
            .on_click(cx.listener(|this, _, _, cx| {
                this.state.update(cx, |st, cx| {
                    st.open_dialog = Some(ActiveDialog::NewCollection {
                        parent_key: None,
                        initial: String::new(),
                    });
                    cx.notify();
                });
            }))
            .child(icon("plus", 15., theme.muted_foreground));

        let header_actions = div()
            .flex()
            .items_center()
            .gap(px(2.))
            .child(sort_btn)
            .child(group_btn)
            .child(add_btn)
            .into_any_element();

        let mut sec = div().flex().flex_col().w_full();

        // Wrap COLLECTIONS header as a drop target for reparenting dragged collections to top level
        sec = sec.child(
            div()
                .id("sidebar-collections-root-drop")
                .rounded(px(theme.radius_md))
                .border_1()
                .border_color(Hsla::transparent_black())
                .drag_over::<DragCollectionPayload>(move |style, _payload, _window, _cx| {
                    style.bg(drop_bg).border_color(drop_border)
                })
                .on_drop::<DragCollectionPayload>(cx.listener(
                    |this, payload: &DragCollectionPayload, _window, cx| {
                        this.state.update(cx, |st, cx| {
                            st.reparent_collection(&payload.key, None, cx);
                        });
                    },
                ))
                .child(self.movable_section_header(
                    SidebarSection::Collections,
                    snap.collections_section_open,
                    Some(header_actions),
                    theme,
                    cx,
                )),
        );

        if snap.collections_section_open {
            if rows.is_empty() {
                sec = sec.child(
                    div()
                        .pl(px(24.))
                        .py(px(4.))
                        .text_size(px(12. * theme.scale))
                        .text_color(theme.muted_foreground)
                        .child(tr(MsgId::SidebarNoCollectionsShort)),
                );
            } else {
                let mut seen_col_keys = HashSet::new();
                let ordered_collections: Rc<[LibraryView]> = rows
                    .iter()
                    .filter_map(|r| match r {
                        CollectionListRow::Item(item)
                            if seen_col_keys.insert(item.col.key.clone()) =>
                        {
                            Some(LibraryView::Collection(item.col.key.clone()))
                        }
                        _ => None,
                    })
                    .collect::<Vec<_>>()
                    .into();
                for (idx, row) in rows.iter().enumerate() {
                    match row {
                        CollectionListRow::Header(hdr) => {
                            sec = sec.child(self.render_collection_group_header(
                                idx,
                                hdr,
                                idx > 0,
                                theme,
                                cx,
                            ));
                        }
                        CollectionListRow::Item(item) => {
                            sec = sec.child(self.render_collection_row(
                                idx,
                                item,
                                snap,
                                &ordered_collections,
                                theme,
                                cx,
                            ));
                        }
                    }
                }
            }
        }

        sec
    }

    fn render_collection_group_header(
        &self,
        idx: usize,
        hdr: &CollectionHeaderRow,
        add_top_gap: bool,
        theme: &ThemeTokens,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let hover_bg = with_alpha(theme.foreground, 0.05);
        let glass = theme.glass;
        let id_click = hdr.id.clone();
        let section_for_menu = hdr.section.clone();

        let mut row = div()
            .id(("col-grp-hdr", idx))
            .relative()
            .flex()
            .min_h(px(24.))
            .w_full()
            .items_center()
            .gap(px(6.))
            .rounded(px(theme.radius_md))
            .pl(px(6.))
            .pr(px(8.))
            .cursor_pointer()
            .when(add_top_gap, |d| d.mt(px(6.)))
            .hover(move |s| s.bg(hover_bg))
            .active(move |s| {
                s.bg(glass.accordion_pressed_fill(hover_bg))
                    .shadow(glass.accordion_pressed_shadows())
            })
            .on_click(cx.listener(move |this, _, _, cx| {
                let gid = id_click.clone();
                this.state.update(cx, |st, cx| {
                    st.toggle_collection_group_collapsed(&gid, cx);
                });
            }))
            .child(icon(
                if hdr.collapsed {
                    "chevron-right"
                } else {
                    "chevron-down"
                },
                12.,
                theme.muted_foreground,
            ));

        if let Some(ref cid) = hdr.color {
            if let Some(hex) = palette_hex(cid) {
                let dot_col = theme.adapt_accent(parse_hex_color(hex).unwrap_or(theme.primary));
                row = row.child(div().size(px(8.)).flex_none().rounded_full().bg(dot_col));
            }
        } else if hdr.id == "pinned" {
            row = row.child(icon("pin", 11., theme.muted_foreground));
        }

        row = row
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .overflow_hidden()
                    .whitespace_nowrap()
                    .text_ellipsis()
                    .text_size(px(11. * theme.scale))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(theme.muted_foreground)
                    .when(is_rtl(&hdr.label), |d| d.text_right())
                    .child(auto_bidi(&hdr.label)),
            )
            .child(
                div()
                    .flex_none()
                    .text_size(px(11. * theme.scale))
                    .text_color(theme.muted_foreground)
                    .child(hdr.count.to_string()),
            );

        if let Some(sec_name) = section_for_menu {
            row = row.on_mouse_down(
                MouseButton::Right,
                cx.listener(move |this, ev: &MouseDownEvent, _window, cx| {
                    let pos = ev.position;
                    let sname = sec_name.clone();
                    this.state.update(cx, |st, cx| {
                        st.open_popup_menu(
                            pos,
                            185.,
                            vec![
                                PopupMenuItem::Action {
                                    label: tr(MsgId::SidebarRenameSection).to_string(),
                                    icon: Some("pencil".into()),
                                    shortcut: None,
                                    checked: false,
                                    danger: false,
                                    disabled: false,
                                    action: MenuAction::OpenRenameCollectionSectionDialog(
                                        sname.clone(),
                                    ),
                                },
                                PopupMenuItem::Action {
                                    label: tr(MsgId::SidebarDeleteSection).to_string(),
                                    icon: Some("trash-2".into()),
                                    shortcut: None,
                                    checked: false,
                                    danger: true,
                                    disabled: false,
                                    action: MenuAction::DeleteCollectionSection(sname),
                                },
                            ],
                            cx,
                        );
                    });
                }),
            );
        }

        row
    }

    fn render_collection_row(
        &self,
        idx: usize,
        row: &CollectionItemRow,
        snap: &SidebarSnapshot,
        ordered_collections: &Rc<[LibraryView]>,
        theme: &ThemeTokens,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let hover_bg = with_alpha(theme.foreground, 0.05);
        let col = &row.col;
        let selected =
            snap.is_view_selected(snap.library_id, &LibraryView::Collection(col.key.clone()));
        let active = selected
            && !row.pinned_copy
            && matches!(&snap.view, LibraryView::Collection(key) if *key == col.key);
        let expanded = !row.pinned_copy && snap.expanded_collections.contains(&col.key);
        let style = snap.collection_styles.style_of(&col.key);
        let is_pinned = snap.collection_styles.is_pinned(&col.key);

        let icon_name: String = style.icon.clone().unwrap_or_else(|| {
            if expanded || selected {
                "folder-open-filled".into()
            } else {
                "folder-filled".into()
            }
        });

        let tint = if let Some(hex) = style.color.as_deref().and_then(palette_hex) {
            let base = parse_hex_color(hex)
                .unwrap_or_else(|| collection_folder_color(&col.key, theme.dark));
            theme.adapt_accent(base)
        } else if snap.collection_styles.group == CollectionGroupKey::Colour {
            theme.muted_foreground
        } else {
            collection_folder_color(&col.key, theme.dark)
        };

        let label_color = if selected {
            theme.primary_deep
        } else {
            with_alpha(theme.foreground, 0.9)
        };

        let key_for_toggle = col.key.clone();
        let key_for_select = col.key.clone();
        let ordered_for_click = Rc::clone(ordered_collections);
        let key_for_item_drop = col.key.clone();
        let key_for_col_drop = col.key.clone();
        let key_for_menu = col.key.clone();
        let name_for_menu = col.name.clone();
        let key_for_unpin = col.key.clone();
        let is_nested = col.parent_key.is_some();
        let has_children = row.has_children;
        let drop_bg = theme.primary_tint;
        let drop_border = theme.primary_line;

        let mut chevron_slot = div()
            .id(("col-chev", idx))
            .flex()
            .size(px(16.))
            .flex_none()
            .items_center()
            .justify_center();

        if has_children {
            chevron_slot = chevron_slot
                .role(Role::DisclosureTriangle)
                .aria_label(tr(if expanded {
                    MsgId::A11yCollapseSubcollections
                } else {
                    MsgId::A11yExpandSubcollections
                }))
                .aria_expanded(expanded)
                .cursor_pointer()
                .on_click(cx.listener(move |this, _, _, cx| {
                    let k = key_for_toggle.clone();
                    this.state.update(cx, |st, cx| {
                        if !st.expanded_collections.remove(&k) {
                            st.expanded_collections.insert(k);
                        }
                        cx.notify();
                    });
                }))
                .child(icon(
                    if expanded {
                        "chevron-down"
                    } else {
                        theme.dir.directional_icon("chevron-right")
                    },
                    14.,
                    theme.muted_foreground,
                ));
        }

        let col_rtl = is_rtl(&col.name);
        let col_display_name = auto_bidi(&col.name);

        let mut body = div()
            .id(("col-row", idx))
            .debug_selector(move || format!("col-row-{idx}"))
            .flex()
            .flex_row_dir(theme.dir)
            .flex_1()
            .min_w_0()
            .min_h(px(26.))
            .items_center()
            .gap(px(6.))
            .cursor_pointer()
            // On release: dragging a collection to move it must not open it.
            .on_click(cx.listener(move |this, ev: &ClickEvent, window, cx| {
                let mods = ev.modifiers();
                let ctrl = mods.control || mods.platform;
                let shift = mods.shift;
                let target = LibraryView::Collection(key_for_select.clone());
                let ordered = Rc::clone(&ordered_for_click);
                this.state.update(cx, |st, cx| {
                    if ctrl {
                        let lib_id = st.library_id;
                        st.toggle_select_view(lib_id, target, cx);
                    } else if shift {
                        let lib_id = st.library_id;
                        if st.view == target {
                            st.set_view(target, cx);
                        } else {
                            let anchor = st.view.clone();
                            st.range_select_views(lib_id, anchor, target, &ordered, cx);
                        }
                    } else {
                        st.set_view(target, cx);
                    }
                });
                window.focus(&this.focus_handle, cx);
            }))
            .child(icon(&icon_name, 15., tint))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .overflow_hidden()
                    .whitespace_nowrap()
                    .text_ellipsis()
                    .text_size(px(13. * theme.scale))
                    .font_weight(if selected {
                        FontWeight::SEMIBOLD
                    } else {
                        FontWeight::NORMAL
                    })
                    .text_color(label_color)
                    .when(col_rtl || theme.dir.is_rtl(), |d| d.text_right())
                    .child(col_display_name),
            );

        if row.pinned_copy {
            let unpin_hover = with_alpha(theme.foreground, 0.08);
            // Compact subtle unpin icon only taking 14px so pinned names keep maximum width.
            body = body.child(
                div()
                    .id(("col-pin-badge", idx))
                    .flex()
                    .size(px(14.))
                    .flex_none()
                    .items_center()
                    .justify_center()
                    .rounded(px(theme.radius_sm))
                    .cursor_pointer()
                    .hover(move |s| s.bg(unpin_hover))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        let k = key_for_unpin.clone();
                        this.state.update(cx, |st, cx| {
                            st.toggle_pin_collection(&k, cx);
                        });
                    }))
                    .child(icon("pin", 10., with_alpha(theme.muted_foreground, 0.65))),
            );
        }

        if col.item_count > 0 {
            body = body.child(count_badge(col.item_count, theme));
        }

        let drag_payload = DragCollectionPayload {
            key: col.key.clone(),
            name: col.name.clone(),
        };

        let row_el = div()
            .id(("col-drop-row", idx))
            .role(Role::TreeItem)
            .aria_label(col.name.clone())
            .aria_selected(selected)
            .when(has_children, |d| d.aria_expanded(expanded))
            .when(active, |d| d.aria_active_descendant())
            .flex()
            .flex_row_dir(theme.dir)
            .min_h(px(28.))
            .mb(px(1.))
            .w_full()
            .items_center()
            .gap(px(6.))
            .rounded(px(theme.radius_md))
            .border_1()
            .ps(theme.dir, px(6. + row.depth as f32 * 14.))
            .pe(theme.dir, px(8.))
            .when(selected, |d| {
                d.bg(theme.background)
                    .border_color(theme.pill_ring_color())
                    .shadow(theme.pill_shadow())
            })
            .when(!selected, |d| {
                d.border_color(Hsla::transparent_black())
                    .hover(move |s| s.bg(hover_bg))
            })
            .on_drag(
                drag_payload,
                |payload: &DragCollectionPayload,
                 _pos: Point<Pixels>,
                 _window: &mut Window,
                 cx: &mut App| {
                    let name = payload.name.clone();
                    cx.new(|_| DragCollectionGhost { name })
                },
            )
            .drag_over::<DragItemsPayload>(move |style, _payload, _window, _cx| {
                style.bg(drop_bg).border_color(drop_border)
            })
            .on_drop::<DragItemsPayload>(cx.listener(
                move |this, payload: &DragItemsPayload, _window, cx| {
                    let k = key_for_item_drop.clone();
                    this.state.update(cx, |st, cx| {
                        st.add_items_to_collection(&payload.keys, &k, cx);
                    });
                },
            ))
            .drag_over::<DragCollectionPayload>(move |style, _payload, _window, _cx| {
                style.bg(drop_bg).border_color(drop_border)
            })
            .on_drop::<DragCollectionPayload>(cx.listener(
                move |this, payload: &DragCollectionPayload, _window, cx| {
                    let target = key_for_col_drop.clone();
                    if payload.key != target {
                        this.state.update(cx, |st, cx| {
                            st.reparent_collection(&payload.key, Some(&target), cx);
                        });
                    }
                },
            ))
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(move |this, ev: &MouseDownEvent, _window, cx| {
                    let pos = ev.position;
                    let k = key_for_menu.clone();
                    let n = name_for_menu.clone();
                    this.state.update(cx, |st, cx| {
                        let library_id = st.library_id;
                        let mut menu = vec![
                            PopupMenuItem::Action {
                                label: tr(MsgId::SidebarOpenInNewTab).to_string(),
                                icon: Some("library".into()),
                                shortcut: None,
                                checked: false,
                                danger: false,
                                disabled: false,
                                action: MenuAction::NewLibraryTab(Some((
                                    library_id,
                                    LibraryView::Collection(k.clone()),
                                ))),
                            },
                            PopupMenuItem::Separator,
                            PopupMenuItem::Action {
                                label: if is_pinned {
                                    tr(MsgId::SidebarUnpin).to_string()
                                } else {
                                    tr(MsgId::SidebarPinToTop).to_string()
                                },
                                icon: Some(if is_pinned { "pin-off" } else { "pin" }.into()),
                                shortcut: None,
                                checked: false,
                                danger: false,
                                disabled: false,
                                action: MenuAction::TogglePinCollection(k.clone()),
                            },
                            PopupMenuItem::Action {
                                label: tr(MsgId::SidebarChangeColour).to_string(),
                                icon: Some("palette".into()),
                                shortcut: None,
                                checked: false,
                                danger: false,
                                disabled: false,
                                action: MenuAction::OpenCollectionStylePicker {
                                    key: k.clone(),
                                    tab: "color".into(),
                                },
                            },
                            PopupMenuItem::Action {
                                label: tr(MsgId::SidebarChangeIcon).to_string(),
                                icon: Some("shapes".into()),
                                shortcut: None,
                                checked: false,
                                danger: false,
                                disabled: false,
                                action: MenuAction::OpenCollectionStylePicker {
                                    key: k.clone(),
                                    tab: "icon".into(),
                                },
                            },
                        ];

                        if !is_nested {
                            menu.push(PopupMenuItem::Action {
                                label: tr(MsgId::SidebarMoveToSection).to_string(),
                                icon: Some("folder-tree".into()),
                                shortcut: None,
                                checked: false,
                                danger: false,
                                disabled: false,
                                action: MenuAction::OpenCollectionStylePicker {
                                    key: k.clone(),
                                    tab: "section".into(),
                                },
                            });
                        } else {
                            menu.push(PopupMenuItem::Action {
                                label: tr(MsgId::SidebarMoveToTopLevel).to_string(),
                                icon: Some("corner-left-up".into()),
                                shortcut: None,
                                checked: false,
                                danger: false,
                                disabled: false,
                                action: MenuAction::MoveCollectionToTopLevel(k.clone()),
                            });
                        }

                        menu.push(PopupMenuItem::Separator);
                        menu.push(PopupMenuItem::Action {
                            label: tr(MsgId::SidebarNewSubcollection).to_string(),
                            icon: Some("folder-plus".into()),
                            shortcut: None,
                            checked: false,
                            danger: false,
                            disabled: false,
                            action: MenuAction::OpenNewCollectionDialog(Some(k.clone())),
                        });
                        menu.push(PopupMenuItem::Action {
                            label: tr(MsgId::SidebarRenameEllipsis).to_string(),
                            icon: Some("pencil".into()),
                            shortcut: None,
                            checked: false,
                            danger: false,
                            disabled: false,
                            action: MenuAction::OpenRenameCollectionDialog {
                                key: k.clone(),
                                current: n.clone(),
                            },
                        });
                        menu.push(PopupMenuItem::Action {
                            label: tr(MsgId::SidebarExportCollection).to_string(),
                            icon: Some("download".into()),
                            shortcut: None,
                            checked: false,
                            danger: false,
                            disabled: false,
                            action: MenuAction::ExportCollection {
                                key: k.clone(),
                                name: n.clone(),
                            },
                        });
                        menu.extend(copy_view_link_entry(LibraryView::Collection(k.clone())));
                        menu.push(PopupMenuItem::Separator);
                        menu.push(PopupMenuItem::Action {
                            label: tr(MsgId::SidebarDeleteCollection).to_string(),
                            icon: Some("trash-2".into()),
                            shortcut: None,
                            checked: false,
                            danger: true,
                            disabled: false,
                            action: MenuAction::ConfirmDeleteCollection {
                                key: k.clone(),
                                name: n.clone(),
                            },
                        });
                        menu.push(PopupMenuItem::Action {
                            label: tr(MsgId::SidebarDeleteCollectionAndItems).to_string(),
                            icon: Some("trash-2".into()),
                            shortcut: None,
                            checked: false,
                            danger: true,
                            disabled: false,
                            action: MenuAction::ConfirmDeleteCollectionAndItems { key: k, name: n },
                        });
                        #[cfg(not(target_arch = "wasm32"))]
                        menu.extend(st.plugin_collection_menu_items(
                            library_id,
                            &LibraryView::Collection(key_for_menu.clone()),
                        ));

                        st.open_popup_menu(pos, 225., menu, cx);
                    });
                }),
            )
            .child(sidebar_glow_layer(theme, 8.))
            .child(chevron_slot)
            .child(body);

        // Files dragged in from the desktop go into this collection.
        #[cfg(not(target_arch = "wasm32"))]
        let row_el = {
            let key_for_file_drop = col.key.clone();
            row_el
                .drag_over::<ExternalPaths>(move |style, _paths, _window, _cx| {
                    style.bg(drop_bg).border_color(drop_border)
                })
                .on_drop::<ExternalPaths>(cx.listener(
                    move |this, paths: &ExternalPaths, _window, cx| {
                        let files = paths.paths().to_vec();
                        let key = key_for_file_drop.clone();
                        this.state.update(cx, |st, cx| {
                            st.add_dropped_files(files, Some(key), cx);
                        });
                    },
                ))
        };

        row_el
    }

    fn render_group_libraries_section(
        &self,
        group_libs: &[(Library, bool)],
        snap: &SidebarSnapshot,
        theme: &ThemeTokens,
        cx: &mut Context<Self>,
    ) -> Div {
        let hover_bg = with_alpha(theme.foreground, 0.05);
        let mut sec = div().flex().flex_col().w_full();

        sec = sec.child(self.movable_section_header(
            SidebarSection::GroupLibraries,
            snap.groups_section_open,
            None,
            theme,
            cx,
        ));

        if snap.groups_section_open {
            if group_libs.is_empty() {
                sec = sec.child(
                    div()
                        .ps(theme.dir, px(24.))
                        .py(px(4.))
                        .text_size(px(12. * theme.scale))
                        .text_color(theme.muted_foreground)
                        .text_start(theme.dir)
                        .child(tr(MsgId::SidebarAllGroupsHidden)),
                );
            }
            let group_ids: Rc<[i64]> = group_libs.iter().map(|(l, _)| l.id).collect::<Vec<_>>().into();
            for (idx, (lib, hidden)) in group_libs.iter().enumerate() {
                let hidden = *hidden;
                let selected = snap.is_view_selected(lib.id, &LibraryView::MyLibrary);
                // A hidden group is grey, also while it is open.
                let (icon_color, label_color) = if hidden {
                    let grey = with_alpha(theme.foreground, 0.45);
                    (grey, grey)
                } else if selected {
                    (theme.primary, theme.primary_deep)
                } else {
                    (theme.muted_foreground, with_alpha(theme.foreground, 0.9))
                };
                let lib_id = lib.id;
                let group_ids_for_click = Rc::clone(&group_ids);

                let mut row = div()
                    .id(("group-lib", idx))
                    .debug_selector(move || format!("group-lib-{lib_id}"))
                    .flex()
                    .flex_row_dir(theme.dir)
                    .min_h(px(28.))
                    .mb(px(1.))
                    .w_full()
                    .items_center()
                    .gap(px(6.))
                    .rounded(px(theme.radius_md))
                    .border_1()
                    .ps(theme.dir, px(24.))
                    .pe(theme.dir, px(8.))
                    .cursor_pointer()
                    .when(selected, |d| {
                        d.bg(theme.background)
                            .border_color(theme.pill_ring_color())
                            .shadow(theme.pill_shadow())
                    })
                    .when(!selected, |d| {
                        d.border_color(Hsla::transparent_black())
                            .hover(move |s| s.bg(hover_bg))
                    })
                    .click_timing(ClickTiming::Press)
                    .on_click(cx.listener(move |this, ev: &ClickEvent, window, cx| {
                        let mods = ev.modifiers();
                        let ctrl = mods.control || mods.platform;
                        let shift = mods.shift;
                        let ids = Rc::clone(&group_ids_for_click);
                        this.state.update(cx, |st, cx| {
                            if ctrl {
                                st.toggle_select_view(lib_id, LibraryView::MyLibrary, cx);
                            } else if shift {
                                let anchor_pos = if st.view == LibraryView::MyLibrary {
                                    ids.iter().position(|&id| id == st.library_id)
                                } else {
                                    None
                                };
                                let target_pos = ids.iter().position(|&id| id == lib_id);
                                if let (Some(a), Some(b)) = (anchor_pos, target_pos) {
                                    let (lo, hi) = if a <= b { (a, b) } else { (b, a) };
                                    if lo == hi {
                                        st.switch_library(lib_id, LibraryView::MyLibrary, cx);
                                    } else {
                                        // Populate all other range members, then toggle `lib_id`
                                        // in so `AppState` runs a single reload and notify.
                                        st.selected_views = ids[lo..=hi]
                                            .iter()
                                            .copied()
                                            .filter(|&id| id != lib_id)
                                            .map(|id| (id, LibraryView::MyLibrary))
                                            .collect();
                                        st.toggle_select_view(lib_id, LibraryView::MyLibrary, cx);
                                    }
                                } else {
                                    st.toggle_select_view(lib_id, LibraryView::MyLibrary, cx);
                                }
                            } else {
                                st.switch_library(lib_id, LibraryView::MyLibrary, cx);
                            }
                        });
                        window.focus(&this.focus_handle, cx);
                    }))
                    .on_mouse_down(MouseButton::Right, cx.listener(move |this, ev: &MouseDownEvent, _, cx| {
                        this.state.update(cx, |st, cx| {
                            st.open_popup_menu(ev.position, 190., groups_menu(st, Some(lib_id)), cx);
                        });
                    }))
                    .child(sidebar_glow_layer(theme, 8.))
                    .child(icon("users", 16., icon_color))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .text_ellipsis()
                            .text_size(px(13. * theme.scale))
                            .font_weight(if selected {
                                FontWeight::SEMIBOLD
                            } else {
                                FontWeight::NORMAL
                            })
                            .text_color(label_color)
                            .when(is_rtl(&lib.name), |d| d.text_right())
                            .child(auto_bidi(&lib.name)),
                    );

                if self.state.read(cx).can_copy_to(lib_id) {
                    row = copies_items(row, lib_id, theme, cx);
                }
                if !lib.editable {
                    row = row.child(icon("lock", 12., theme.muted_foreground));
                }
                if hidden {
                    let accent = theme.accent;
                    let button = div()
                        .id(("group-lib-eye", idx))
                        .debug_selector(move || format!("group-lib-eye-{lib_id}"))
                        .flex()
                        .size(px(20.))
                        .items_center()
                        .justify_center()
                        .rounded(px(theme.radius_md))
                        .hover(move |s| s.bg(accent))
                        .tooltip(topbar_tooltip(tr(MsgId::SidebarShowGroupTooltip)))
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.state.update(cx, |st, cx| st.toggle_group_hidden(lib_id, cx));
                        }))
                        .child(icon("eye-off", 13., theme.muted_foreground));
                    // The row would open the group otherwise.
                    let button = div().flex_none().on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation()).child(button);
                    row = row.child(button);
                }

                sec = sec.child(row);
            }
        }

        sec
    }

    #[allow(clippy::too_many_arguments)]
    fn render_tags_pane(
        &self,
        snap: &SidebarSnapshot,
        has_visible_tags: bool,
        total_filtered: usize,
        shown_tags: &[TagCount],
        tags_fraction: f32,
        tags_stretch: f32,
        theme: &ThemeTokens,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let accent = theme.accent;
        let show_auto = snap.show_auto_tags;
        let has_filter = !snap.tag_filter.is_empty();

        let menu_btn = div()
            .id("sidebar-tags-menu-btn")
            .flex()
            .size(px(24.))
            .flex_none()
            .items_center()
            .justify_center()
            .rounded(px(theme.radius_md))
            .cursor_pointer()
            .hover(move |s| s.bg(accent))
            .tooltip(topbar_tooltip(tr(MsgId::SidebarTagOptions)))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, ev: &MouseDownEvent, _window, cx| {
                    let pos = ev.position;
                    let mut items = vec![PopupMenuItem::Action {
                        label: tr(MsgId::SidebarDisplayAutomatic).to_string(),
                        icon: None,
                        shortcut: None,
                        checked: show_auto,
                        danger: false,
                        disabled: false,
                        action: MenuAction::ToggleShowAutoTags,
                    }];
                    if has_filter {
                        items.push(PopupMenuItem::Action {
                            label: tr(MsgId::SidebarDeselectAll).to_string(),
                            icon: Some("x".into()),
                            shortcut: None,
                            checked: false,
                            danger: false,
                            disabled: false,
                            action: MenuAction::ClearTagFilter,
                        });
                    }
                    items.push(PopupMenuItem::Separator);
                    items.push(PopupMenuItem::Action {
                        label: tr(MsgId::SidebarDeleteAutomaticTags).to_string(),
                        icon: Some("trash-2".into()),
                        shortcut: None,
                        checked: false,
                        danger: true,
                        disabled: false,
                        action: MenuAction::ConfirmDeleteAutomaticTags,
                    });
                    this.state.update(cx, |st, cx| {
                        st.open_popup_menu(pos, 190., items, cx);
                    });
                }),
            )
            .child(icon("ellipsis", 14., theme.muted_foreground))
            .into_any_element();

        let mut pane = div()
            .flex()
            .flex_col()
            .w_full()
            .min_h_0()
            .when(snap.tags_section_open, |d| {
                d.h(relative(tags_fraction)).min_h(px(120.)).flex_none()
            })
            .when(!snap.tags_section_open, |d| d.flex_none());

        pane = pane.child(section_header(
            "sidebar-hdr-tags",
            tr(MsgId::SidebarHdrTags),
            Some("tag"),
            snap.tags_section_open,
            Some(menu_btn),
            theme,
            cx.listener(|this, _, _, cx| {
                this.state.update(cx, |st, cx| {
                    let next = !st.tags_section_open;
                    st.set_tags_section_open(next, cx);
                });
            }),
        ));

        if !snap.tags_section_open {
            return pane;
        }

        // Tag filter input row
        let mut search_bar = div()
            .mb(px(6.))
            .flex()
            .h(px(crate::grow(theme.scale, 26.)))
            .flex_none()
            .w_full()
            .items_center()
            .gap(px(6.))
            .rounded(px(theme.radius_md))
            .bg(theme.background)
            .border_1()
            .border_color(theme.border)
            .px(px(8.))
            .child(icon("search", 13., theme.muted_foreground))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .child(self.tag_filter_input.clone()),
            );

        if !snap.tag_search_query.is_empty() {
            let hover_bg = with_alpha(theme.foreground, 0.08);
            search_bar = search_bar.child(
                div()
                    .id("sidebar-tag-filter-clear")
                    .flex()
                    .size(px(16.))
                    .flex_none()
                    .items_center()
                    .justify_center()
                    .rounded_full()
                    .cursor_pointer()
                    .hover(move |s| s.bg(hover_bg))
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.tag_filter_input
                            .update(cx, |inp, cx| inp.set_text("", cx));
                        this.state.update(cx, |st, cx| {
                            st.tag_search_query.clear();
                            cx.notify();
                        });
                    }))
                    .child(icon("x", 11., theme.muted_foreground)),
            );
        }

        pane = pane.child(search_bar);

        // Active filter tags that aren't in the top `TAG_LIMIT` slice stay visible at the front.
        let mut extra_active: Vec<TagCount> = Vec::new();
        if !snap.tag_filter.is_empty() {
            let shown_set: HashSet<&str> = shown_tags.iter().map(|t| t.tag.as_str()).collect();
            for active_tag in &snap.tag_filter {
                if !shown_set.contains(active_tag.as_str()) {
                    extra_active.push(TagCount {
                        tag: active_tag.clone(),
                        count: 0,
                    });
                }
            }
        }

        let hover_ring = with_alpha(theme.primary, 0.5);
        let mut wrap = div().flex().flex_wrap().items_start().gap(px(4.)).w_full();

        if extra_active.is_empty() && shown_tags.is_empty() {
            wrap = wrap.child(
                div()
                    .px(px(4.))
                    .py(px(2.))
                    .text_size(px(12. * theme.scale))
                    .text_color(theme.muted_foreground)
                    .child(if snap.tags_loading {
                        tr(MsgId::SidebarLoadingTags)
                    } else if !has_visible_tags {
                        tr(MsgId::SidebarNoTags)
                    } else {
                        tr(MsgId::SidebarNoMatchingTags)
                    }),
            );
        } else {
            for (idx, tag) in extra_active
                .iter()
                .rev()
                .chain(shown_tags.iter())
                .enumerate()
            {
                let active = snap.tag_filter.iter().any(|t| t == &tag.tag);
                let color_info = snap.tag_colors.get(&tag.tag);
                let dot_color = color_info.and_then(|c| parse_hex_color(&c.color));
                let slot_num = color_info
                    .filter(|c| c.position < 9)
                    .map(|c| c.position + 1);
                let has_color = dot_color.is_some();
                let tag_for_click = tag.tag.clone();
                let tag_for_drop = tag.tag.clone();
                let tag_for_menu = tag.tag.clone();
                let tag_drop_bg = theme.primary_tint;
                let tag_drop_border = theme.primary;
                let active_border = with_alpha(theme.primary, 0.55);
                let active_hover_border = theme.primary;

                let mut pill = div()
                    .id(("tag-pill", idx))
                    .debug_selector(move || format!("sidebar-tag-pill-{idx}"))
                    .flex()
                    .flex_none()
                    .h(px(crate::grow(theme.scale, 24.)))
                    .max_w_full()
                    .items_center()
                    .gap(px(5.))
                    .rounded_full()
                    .border_1()
                    .px(px(10.))
                    .cursor_pointer()
                    .when(active, |d| {
                        d.bg(theme.primary_tint)
                            .border_color(active_border)
                            .shadow(theme.sm_shadow())
                            .hover(move |s| s.border_color(active_hover_border))
                    })
                    .when(!active, |d| {
                        d.bg(theme.background)
                            .border_color(theme.border)
                            .hover(move |s| s.border_color(hover_ring))
                    })
                    .drag_over::<DragItemsPayload>(move |style, _payload, _window, _cx| {
                        style.bg(tag_drop_bg).border_color(tag_drop_border)
                    })
                    .on_drop::<DragItemsPayload>(cx.listener(
                        move |this, payload: &DragItemsPayload, _window, cx| {
                            let t = tag_for_drop.clone();
                            this.state.update(cx, |st, cx| {
                                st.add_tag_to_items(&payload.keys, &t, cx);
                            });
                        },
                    ))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        let t = tag_for_click.clone();
                        this.state.update(cx, |st, cx| {
                            st.toggle_tag_filter(&t, cx);
                        });
                    }))
                    .on_mouse_down(
                        MouseButton::Right,
                        cx.listener(move |this, ev: &MouseDownEvent, _window, cx| {
                            let pos = ev.position;
                            let t = tag_for_menu.clone();
                            let mut items = vec![PopupMenuItem::Action {
                                label: tr(MsgId::SidebarAssignColorSlots).to_string(),
                                icon: Some("palette".into()),
                                shortcut: None,
                                checked: false,
                                danger: false,
                                disabled: false,
                                action: MenuAction::OpenTagColorPicker(t.clone()),
                            }];
                            if has_color {
                                items.push(PopupMenuItem::Action {
                                    label: tr(MsgId::SidebarRemoveColour).to_string(),
                                    icon: Some("circle-slash".into()),
                                    shortcut: None,
                                    checked: false,
                                    danger: false,
                                    disabled: false,
                                    action: MenuAction::RemoveTagColor(t.clone()),
                                });
                            }
                            items.push(PopupMenuItem::Action {
                                label: tr(MsgId::SidebarRenameTag).to_string(),
                                icon: Some("pencil".into()),
                                shortcut: None,
                                checked: false,
                                danger: false,
                                disabled: false,
                                action: MenuAction::OpenRenameTagDialog(t.clone()),
                            });
                            items.push(PopupMenuItem::Action {
                                label: tr(MsgId::SidebarMergeIntoTag).to_string(),
                                icon: Some("git-merge".into()),
                                shortcut: None,
                                checked: false,
                                danger: false,
                                disabled: false,
                                action: MenuAction::OpenMergeTagDialog(t.clone()),
                            });
                            items.push(PopupMenuItem::Separator);
                            items.push(PopupMenuItem::Action {
                                label: tr(MsgId::SidebarDeleteTagEllipsis).to_string(),
                                icon: Some("trash-2".into()),
                                shortcut: None,
                                checked: false,
                                danger: true,
                                disabled: false,
                                action: MenuAction::ConfirmDeleteTag(t),
                            });
                            this.state.update(cx, |st, cx| {
                                st.open_popup_menu(pos, 200., items, cx);
                            });
                        }),
                    );

                if active {
                    pill = pill.child(icon("check", 12., theme.primary_deep));
                }

                if let Some(c) = dot_color {
                    pill = pill.child(div().size(px(7.)).flex_none().rounded_full().bg(c));
                }

                pill = pill.child(
                    div()
                        .max_w(px(crate::grow(theme.scale, 200.)))
                        .overflow_hidden()
                        .whitespace_nowrap()
                        .text_ellipsis()
                        .text_size(px(12. * theme.scale))
                        .font_weight(if active {
                            FontWeight::SEMIBOLD
                        } else {
                            FontWeight::NORMAL
                        })
                        .text_color(if active {
                            theme.primary_deep
                        } else {
                            theme.secondary_foreground
                        })
                        .when(is_rtl(&tag.tag), |d| d.text_right())
                        .child(auto_bidi(&tag.tag)),
                );

                if let Some(slot) = slot_num {
                    pill = pill.child(
                        div()
                            .flex_none()
                            .text_size(px(10. * theme.scale))
                            .font_family(theme.font_mono.clone())
                            .text_color(if active {
                                theme.primary_deep
                            } else {
                                theme.muted_foreground
                            })
                            .child(slot.to_string()),
                    );
                }

                wrap = wrap.child(pill);
            }

            if total_filtered > TAG_LIMIT {
                wrap = wrap.child(
                    div()
                        .flex()
                        .h(px(crate::grow(theme.scale, 24.)))
                        .items_center()
                        .px(px(6.))
                        .text_size(px(12. * theme.scale))
                        .text_color(theme.muted_foreground)
                        .child(zn_ui_theme::tf(
                        MsgId::SidebarPlusMore,
                        &[("count", zn_i18n::Arg::Int((total_filtered - TAG_LIMIT) as i64))],
                    )),
                );
            }
        }

        pane.child(elastic_viewport_with_inertia(
            &self.tags_elastic,
            &self.tags_inertia,
            tags_stretch,
            {
                let scroll = self.tags_scroll.clone();
                move || ScrollEdges::of_handle(&scroll)
            },
            div()
                .id("sidebar-tags-scroll")
                .flex_1()
                .min_h_0()
                .w_full()
                .overflow_y_scroll()
                .track_scroll(&self.tags_scroll)
                .pr(px(4.))
                .pb(px(6.))
                .child(wrap),
        ))
    }
}

impl Render for SidebarView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        hot_call(|| self.render_inner(window, cx))
    }
}

fn section_header(
    id: &'static str,
    label: impl Into<SharedString>,
    leading_icon: Option<&'static str>,
    open: bool,
    action: Option<gpui::AnyElement>,
    theme: &ThemeTokens,
    on_toggle: impl Fn(&gpui::ClickEvent, &mut Window, &mut gpui::App) + 'static,
) -> Stateful<Div> {
    let label: SharedString = label.into();
    let hover_bg = theme.border_soft;
    let glass = theme.glass;
    let mut toggle = div()
        .id(id)
        .flex()
        .flex_row_dir(theme.dir)
        .flex_1()
        .min_w_0()
        .overflow_hidden()
        .items_center()
        .gap(px(5.))
        .ps(theme.dir, px(8.))
        .pe(theme.dir, px(4.))
        .py(px(4.))
        .child(icon(
            if open {
                "chevron-down"
            } else {
                theme.dir.directional_icon("chevron-right")
            },
            12.,
            theme.muted_foreground,
        ));

    if let Some(ic) = leading_icon {
        toggle = toggle.child(icon(ic, 12., theme.muted_foreground));
    }

    toggle = toggle.child(
        div()
            .flex_1()
            .min_w_0()
            .overflow_hidden()
            .text_ellipsis()
            .text_size(px(10.5 * theme.scale))
            .font_weight(FontWeight::SEMIBOLD)
            .text_color(theme.muted_foreground)
            .text_start(theme.dir)
            .whitespace_nowrap()
            .child(label),
    );

    let mut row = div()
        .id(SharedString::from(format!("{id}-row")))
        .relative()
        .flex()
        .flex_row_dir(theme.dir)
        .flex_none()
        .min_h(px(26.))
        .mb(px(4.))
        .w_full()
        .min_w_0()
        .items_center()
        .justify_between()
        .gap(px(4.))
        .rounded(px(theme.radius_md))
        .pe(theme.dir, px(4.))
        .cursor_pointer()
        .hover(move |s| s.bg(hover_bg))
        .active(move |s| {
            s.bg(glass.accordion_pressed_fill(hover_bg))
                .shadow(glass.accordion_pressed_shadows())
        })
        .on_click(on_toggle)
        .child(toggle);

    if let Some(act) = action {
        row = row.child(
            div()
                .flex()
                .flex_none()
                .items_center()
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .child(act),
        );
    }

    row
}

struct SidebarSnapshot {
    library_id: i64,
    view: LibraryView,
    selected_views: Vec<(i64, LibraryView)>,
    section_order: Vec<SidebarSection>,
    library_section_open: bool,
    collections_section_open: bool,
    searches_section_open: bool,
    groups_section_open: bool,
    tags_section_open: bool,
    tags_loading: bool,
    collections_fraction: f32,
    show_auto_tags: bool,
    duplicate_count: i64,
    saved_searches: Vec<SavedSearchInfo>,
    collections: Vec<Collection>,
    expanded_collections: HashSet<String>,
    collection_styles: CollectionStyleStore,
    tag_colors: HashMap<String, TagColor>,
    tag_filter: Vec<String>,
    tag_search_query: String,
}

impl SidebarSnapshot {
    fn is_view_selected(&self, library_id: i64, view: &LibraryView) -> bool {
        if self.selected_views.len() >= 2 {
            self.selected_views
                .iter()
                .any(|(lib, v)| *lib == library_id && v == view)
        } else {
            self.library_id == library_id && self.view == *view
        }
    }
}

/// Compact equality snapshot of every `AppState` and `ThemeTokens` field read by `SidebarView`.
/// Used in `cx.observe(&state, ...)` to skip re-renders when unrelated state changes (such as
/// toggling or resizing the right inspector, selecting items, searching, or toasts).
#[derive(Clone, Debug, PartialEq, Eq)]
struct SidebarObserveSnapshot {
    left_open: bool,
    library_id: i64,
    view: LibraryView,
    selected_views: Vec<(i64, LibraryView)>,
    section_order: Vec<SidebarSection>,
    library_section_open: bool,
    collections_section_open: bool,
    searches_section_open: bool,
    groups_section_open: bool,
    tags_section_open: bool,
    tags_loading: bool,
    tags_loaded: bool,
    elastic_scrolling: bool,
    collections_fraction_bits: u32,
    show_auto_tags: bool,
    duplicate_count: i64,
    saved_searches_len: usize,
    saved_searches_ptr: usize,
    saved_searches_hash: u64,
    collections_len: usize,
    collections_ptr: usize,
    collections_hash: u64,
    expanded_collections_len: usize,
    expanded_collections_hash: u64,
    collection_styles_hash: u64,
    libraries_len: usize,
    libraries_ptr: usize,
    libraries_hash: u64,
    hidden_groups: Vec<i64>,
    show_hidden_groups: bool,
    tags_len: usize,
    tags_ptr: usize,
    tags_sample_hash: u64,
    auto_only_tags_len: usize,
    auto_only_tags_hash: u64,
    tag_colors_len: usize,
    tag_colors_hash: u64,
    tag_filter: Vec<String>,
    tag_search_query: String,
    theme_sig: u64,
}

impl SidebarObserveSnapshot {
    fn from_state(st: &AppState, theme: Option<&ThemeTokens>) -> Self {
        let saved_searches_hash = {
            let mut h = DefaultHasher::new();
            st.saved_searches.len().hash(&mut h);
            for s in &st.saved_searches {
                s.key.hash(&mut h);
                s.name.hash(&mut h);
            }
            h.finish()
        };
        let collections_hash = {
            let mut h = DefaultHasher::new();
            st.collections.len().hash(&mut h);
            for c in &st.collections {
                c.key.hash(&mut h);
                c.name.hash(&mut h);
                c.parent_key.hash(&mut h);
                c.item_count.hash(&mut h);
                c.library_id.hash(&mut h);
            }
            h.finish()
        };
        let libraries_hash = {
            let mut h = DefaultHasher::new();
            st.libraries.len().hash(&mut h);
            for l in &st.libraries {
                l.id.hash(&mut h);
                discriminant(&l.library_type).hash(&mut h);
                l.name.hash(&mut h);
                l.editable.hash(&mut h);
                l.files_editable.hash(&mut h);
                l.removed.hash(&mut h);
            }
            h.finish()
        };
        Self {
            left_open: st.left_open,
            library_id: st.library_id,
            view: st.view.clone(),
            selected_views: st.selected_views.clone(),
            section_order: st.shown_sidebar_sections(),
            library_section_open: st.library_section_open,
            collections_section_open: st.collections_section_open,
            searches_section_open: st.searches_section_open,
            groups_section_open: st.groups_section_open,
            tags_section_open: st.tags_section_open,
            tags_loading: st.tags_loading,
            tags_loaded: st.tags_loaded,
            elastic_scrolling: st.elastic_scrolling,
            collections_fraction_bits: st.collections_fraction.to_bits(),
            show_auto_tags: st.show_auto_tags,
            duplicate_count: st.duplicate_count,
            saved_searches_len: st.saved_searches.len(),
            saved_searches_ptr: st.saved_searches.as_ptr() as usize,
            saved_searches_hash,
            collections_len: st.collections.len(),
            collections_ptr: st.collections.as_ptr() as usize,
            collections_hash,
            expanded_collections_len: st.expanded_collections.len(),
            expanded_collections_hash: hash_str_set_xor(&st.expanded_collections),
            collection_styles_hash: hash_collection_styles(&st.collection_styles),
            libraries_len: st.libraries.len(),
            libraries_ptr: st.libraries.as_ptr() as usize,
            libraries_hash,
            hidden_groups: st.hidden_groups.clone(),
            show_hidden_groups: st.show_hidden_groups,
            tags_len: st.tags.len(),
            tags_ptr: st.tags.as_ptr() as usize,
            tags_sample_hash: hash_tags_sample(&st.tags),
            auto_only_tags_len: st.auto_only_tags.len(),
            auto_only_tags_hash: hash_auto_only_tags(&st.auto_only_tags),
            tag_colors_len: st.tag_colors.len(),
            tag_colors_hash: hash_tag_colors(&st.tag_colors),
            tag_filter: st.tag_filter.clone(),
            tag_search_query: st.tag_search_query.clone(),
            theme_sig: hash_theme_sig(st, theme),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct TagsCacheKey {
    tags_len: usize,
    tags_ptr: usize,
    tags_sample_hash: u64,
    show_auto_tags: bool,
    auto_only_tags_len: usize,
    auto_only_tags_hash: u64,
    tag_colors_len: usize,
    tag_colors_hash: u64,
    query_lower: String,
}

impl TagsCacheKey {
    fn from_state(st: &AppState, query_lower: String) -> Self {
        Self {
            tags_len: st.tags.len(),
            tags_ptr: st.tags.as_ptr() as usize,
            tags_sample_hash: hash_tags_sample(&st.tags),
            show_auto_tags: st.show_auto_tags,
            auto_only_tags_len: st.auto_only_tags.len(),
            auto_only_tags_hash: hash_auto_only_tags(&st.auto_only_tags),
            tag_colors_len: st.tag_colors.len(),
            tag_colors_hash: hash_tag_colors(&st.tag_colors),
            query_lower,
        }
    }
}

struct CachedVisibleTags {
    key: TagsCacheKey,
    has_visible_tags: bool,
    total_filtered: usize,
    shown: Rc<[TagCount]>,
}

fn hash_str_set_xor(set: &HashSet<String>) -> u64 {
    let mut acc = 0u64;
    for s in set {
        let mut h = DefaultHasher::new();
        s.hash(&mut h);
        acc ^= h.finish();
    }
    acc
}

fn hash_auto_only_tags(set: &HashSet<String>) -> u64 {
    if set.len() <= 64 {
        hash_str_set_xor(set)
    } else {
        set.len() as u64
    }
}

fn hash_tags_sample(tags: &[TagCount]) -> u64 {
    let mut h = DefaultHasher::new();
    let len = tags.len();
    len.hash(&mut h);
    if len <= 64 {
        for t in tags {
            t.tag.hash(&mut h);
            t.count.hash(&mut h);
        }
    } else {
        for idx in [0, len / 4, len / 2, (len * 3) / 4, len - 1] {
            let t = &tags[idx];
            t.tag.hash(&mut h);
            t.count.hash(&mut h);
        }
    }
    h.finish()
}

fn hash_tag_colors(tag_colors: &HashMap<String, TagColor>) -> u64 {
    let mut acc = 0u64;
    for (k, tc) in tag_colors {
        let mut h = DefaultHasher::new();
        k.hash(&mut h);
        tc.name.hash(&mut h);
        tc.color.hash(&mut h);
        tc.position.hash(&mut h);
        acc ^= h.finish();
    }
    acc
}

fn hash_collection_styles(store: &CollectionStyleStore) -> u64 {
    let mut h = DefaultHasher::new();
    store.sort.hash(&mut h);
    store.group.hash(&mut h);
    store.sections.hash(&mut h);
    store.pins.hash(&mut h);
    store.stamps_seeded.hash(&mut h);
    store.collapsed.len().hash(&mut h);
    hash_str_set_xor(&store.collapsed).hash(&mut h);
    store.styles.len().hash(&mut h);
    let mut styles_acc = 0u64;
    for (k, s) in &store.styles {
        let mut sh = DefaultHasher::new();
        k.hash(&mut sh);
        s.color.hash(&mut sh);
        s.icon.hash(&mut sh);
        s.section.hash(&mut sh);
        styles_acc ^= sh.finish();
    }
    styles_acc.hash(&mut h);
    store.stamps.len().hash(&mut h);
    let mut stamps_acc = 0u64;
    for (k, st) in &store.stamps {
        let mut sh = DefaultHasher::new();
        k.hash(&mut sh);
        st.c.hash(&mut sh);
        st.m.hash(&mut sh);
        st.sig.hash(&mut sh);
        stamps_acc ^= sh.finish();
    }
    stamps_acc.hash(&mut h);
    h.finish()
}

pub(crate) fn hash_theme_sig(st: &AppState, theme: Option<&ThemeTokens>) -> u64 {
    let mut h = DefaultHasher::new();
    discriminant(&st.theme_mode).hash(&mut h);
    st.system_dark.hash(&mut h);
    discriminant(&st.color_scheme).hash(&mut h);
    st.custom_accent.hash(&mut h);
    discriminant(&st.font_choice).hash(&mut h);
    st.base_font_size.to_bits().hash(&mut h);
    discriminant(&st.title_font).hash(&mut h);
    discriminant(&st.card_surface).hash(&mut h);
    discriminant(&st.section_header).hash(&mut h);
    discriminant(&st.base_palette).hash(&mut h);
    discriminant(&st.contrast_level).hash(&mut h);
    discriminant(&st.corner_style).hash(&mut h);
    discriminant(&st.item_header_style).hash(&mut h);
    discriminant(&st.journal_color_style).hash(&mut h);
    st.custom_journal.hash(&mut h);
    st.custom_theme.is_some().hash(&mut h);
    if let Some(t) = theme {
        t.dark.hash(&mut h);
        t.scale.to_bits().hash(&mut h);
        t.locale_generation.hash(&mut h);
        t.base_size.to_bits().hash(&mut h);
        t.primary.h.to_bits().hash(&mut h);
        t.primary.s.to_bits().hash(&mut h);
        t.primary.l.to_bits().hash(&mut h);
        t.background.l.to_bits().hash(&mut h);
        t.card.l.to_bits().hash(&mut h);
        t.foreground.l.to_bits().hash(&mut h);
        t.border.l.to_bits().hash(&mut h);
        t.accent.l.to_bits().hash(&mut h);
        t.muted_foreground.l.to_bits().hash(&mut h);
        t.radius_lg.to_bits().hash(&mut h);
        t.font_sans.hash(&mut h);
        t.font_title.hash(&mut h);
    }
    h.finish()
}

fn contains_ascii_ignore_case(haystack: &str, needle_ascii_lower: &str) -> bool {
    let q = needle_ascii_lower.as_bytes();
    if q.is_empty() {
        return true;
    }
    let h = haystack.as_bytes();
    if q.len() > h.len() {
        return false;
    }
    h.windows(q.len()).any(|w| w.eq_ignore_ascii_case(q))
}

fn cmp_ascii_lowercase(a: &str, b: &str) -> std::cmp::Ordering {
    a.bytes()
        .map(|x| x.to_ascii_lowercase())
        .cmp(b.bytes().map(|y| y.to_ascii_lowercase()))
}

fn compute_visible_tags_top(st: &AppState, query_lower: &str) -> (bool, usize, Rc<[TagCount]>) {
    let filter_auto = !st.show_auto_tags && !st.auto_only_tags.is_empty();
    let has_query = !query_lower.is_empty();
    let mut has_visible_tags = false;
    let mut matching: Vec<(&TagCount, usize)> = Vec::new();
    for t in &st.tags {
        if filter_auto
            && st.auto_only_tags.contains(&t.tag)
            && !st.tag_colors.contains_key(&t.tag)
        {
            continue;
        }
        has_visible_tags = true;
        if has_query && !contains_ascii_ignore_case(&t.tag, query_lower) {
            continue;
        }
        let pos = st
            .tag_colors
            .get(&t.tag)
            .map(|c| c.position)
            .unwrap_or(usize::MAX);
        matching.push((t, pos));
    }
    let total_filtered = matching.len();
    let cmp = |a: &(&TagCount, usize), b: &(&TagCount, usize)| {
        a.1.cmp(&b.1)
            .then_with(|| cmp_ascii_lowercase(&a.0.tag, &b.0.tag))
    };
    if matching.len() > TAG_LIMIT {
        matching.select_nth_unstable_by(TAG_LIMIT, cmp);
        matching.truncate(TAG_LIMIT);
    }
    matching.sort_unstable_by(cmp);
    let shown: Rc<[TagCount]> = matching
        .into_iter()
        .map(|(t, _)| t.clone())
        .collect::<Vec<_>>()
        .into();
    (has_visible_tags, total_filtered, shown)
}

fn step_nav_target(
    targets: &[SidebarNavTarget],
    current: &SidebarNavTarget,
    delta: isize,
) -> Option<SidebarNavTarget> {
    if targets.is_empty() {
        return None;
    }
    let idx = targets.iter().position(|t| t == current).unwrap_or(0) as isize;
    let next = (idx + delta).clamp(0, (targets.len() - 1) as isize) as usize;
    targets.get(next).cloned()
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::TestAppContext;

    #[gpui::test]
    fn tree_keys_move_open_rename_and_delete_as_the_guide_says(cx: &mut TestAppContext) {
        cx.update(|cx| cx.set_global(ThemeTokens::default()));
        let state = cx.new(|_| AppState::open(None, true).expect("demo library"));
        state.update(cx, |st, cx| {
            st.library_section_open = true;
            st.collections_section_open = true;
            st.expanded_collections.clear();
            st.set_view(LibraryView::Collection("COL00001".into()), cx);
        });
        let sidebar = cx.new(|cx| SidebarView::new(state.clone(), cx));
        let press = |cx: &mut TestAppContext, key: &str| {
            sidebar.update(cx, |view, cx| view.handle_tree_key(key, false, cx));
            state.read_with(cx, |st, _| st.view.clone())
        };
        let col = |key: &str| LibraryView::Collection(key.to_owned());
        let expanded =
            |cx: &mut TestAppContext| state.read_with(cx, |st, _| st.expanded_collections.len());

        assert_eq!(press(cx, "right"), col("COL00001"), "first Right only opens");
        assert_eq!(expanded(cx), 1);
        assert_eq!(press(cx, "right"), col("COL00002"), "then moves to the child");
        assert_eq!(press(cx, "left"), col("COL00001"), "Left on a leaf goes up");
        assert_eq!(press(cx, "left"), col("COL00001"), "Left on an open one closes");
        assert_eq!(expanded(cx), 0);
        press(cx, "+");
        assert_eq!(expanded(cx), 1);
        press(cx, "-");
        assert_eq!(expanded(cx), 0);
        assert_eq!(press(cx, "home"), LibraryView::MyLibrary);
        assert_eq!(press(cx, "end"), col("COL00004"));

        press(cx, "f2");
        assert!(state.read_with(cx, |st, _| matches!(
            &st.open_dialog,
            Some(ActiveDialog::RenameCollection { key, .. }) if key == "COL00004"
        )));
        state.update(cx, |st, _| st.open_dialog = None);
        press(cx, "delete");
        assert!(state.read_with(cx, |st, _| matches!(
            &st.open_dialog,
            Some(ActiveDialog::ConfirmDeleteCollection { key, .. }) if key == "COL00004"
        )));

        state.update(cx, |st, _| st.open_dialog = None);
        press(cx, "home");
        press(cx, "delete");
        assert!(state.read_with(cx, |st, _| st.open_dialog.is_none()));

        state.update(cx, |st, cx| {
            st.saved_searches.push(SavedSearchInfo {
                key: "SEARCH01".into(),
                name: "Recent".into(),
            });
            st.set_view(LibraryView::SavedSearch("SEARCH01".into()), cx);
        });
        press(cx, "delete");
        assert!(
            state.read_with(cx, |st, _| matches!(
                &st.open_dialog,
                Some(ActiveDialog::ConfirmDeleteSavedSearch { key, .. }) if key == "SEARCH01"
            )),
            "deleting a saved search asks first"
        );
    }

    #[test]
    fn sidebar_arrow_navigation_steps_across_views_and_collections() {
        let targets = vec![
            SidebarNavTarget::Special(LibraryView::MyLibrary),
            SidebarNavTarget::Special(LibraryView::Unfiled),
            SidebarNavTarget::Collection("COL1".into()),
            SidebarNavTarget::Collection("COL2".into()),
        ];

        assert_eq!(
            step_nav_target(
                &targets,
                &SidebarNavTarget::Special(LibraryView::MyLibrary),
                1
            ),
            Some(SidebarNavTarget::Special(LibraryView::Unfiled))
        );
        assert_eq!(
            step_nav_target(
                &targets,
                &SidebarNavTarget::Special(LibraryView::Unfiled),
                1
            ),
            Some(SidebarNavTarget::Collection("COL1".into()))
        );
        assert_eq!(
            step_nav_target(&targets, &SidebarNavTarget::Collection("COL2".into()), 1),
            Some(SidebarNavTarget::Collection("COL2".into()))
        );
        assert_eq!(
            step_nav_target(&targets, &SidebarNavTarget::Collection("COL1".into()), -1),
            Some(SidebarNavTarget::Special(LibraryView::Unfiled))
        );
        assert_eq!(
            step_nav_target(
                &targets,
                &SidebarNavTarget::Special(LibraryView::MyLibrary),
                -1
            ),
            Some(SidebarNavTarget::Special(LibraryView::MyLibrary))
        );
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[gpui::test]
    fn sidebar_shift_f10_opens_context_menu_for_trash_and_collection(
        cx: &mut gpui::TestAppContext,
    ) {
        use gpui::{Keystroke, size};

        cx.update(|cx| cx.set_global(ThemeTokens::default()));
        let state = cx.update(|cx| {
            cx.new(|_| {
                let mut st = AppState::open(None, true).expect("demo state");
                st.reload_items_sync();
                st.view = LibraryView::Trash;
                st
            })
        });
        let (sidebar, vcx) = cx.add_window_view(|_, cx| SidebarView::new(state.clone(), cx));
        let draw = |vcx: &mut gpui::VisualTestContext| {
            let v = sidebar.clone();
            vcx.draw(point(px(0.), px(0.)), size(px(260.), px(640.)), move |_, _| {
                v.into_element()
            });
        };

        draw(vcx);
        vcx.update(|window, cx| {
            let fh = sidebar.read(cx).focus_handle(cx);
            window.focus(&fh, cx);
        });
        draw(vcx);

        vcx.simulate_event(KeyDownEvent {
            keystroke: Keystroke::parse("shift-f10").unwrap(),
            is_held: false,
            prefer_character_input: false,
        });
        vcx.run_until_parked();

        assert!(vcx.read(|cx| {
            state.read(cx).open_menu.as_ref().is_some_and(|m| {
                m.highlight.is_some()
                    && m.items.iter().any(|it| {
                        matches!(
                            it,
                            PopupMenuItem::Action {
                                action: MenuAction::ConfirmEmptyTrash,
                                ..
                            }
                        )
                    })
            })
        }));
    }
}
