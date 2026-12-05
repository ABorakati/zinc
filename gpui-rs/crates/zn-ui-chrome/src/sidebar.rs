use std::collections::{HashMap, HashSet};

#[cfg(not(target_arch = "wasm32"))]
use gpui::ExternalPaths;
use gpui::{
    div, px, relative, rgb, App, AppContext, Context, Entity, FocusHandle, Focusable, FontWeight,
    Hsla, InteractiveElement, IntoElement, KeyDownEvent, MouseButton, MouseDownEvent,
    MouseMoveEvent, MouseUpEvent, ParentElement, Pixels, Point, Render, ScrollHandle,
    StatefulInteractiveElement, Styled, Window,
};
use zn_ui_state::{
    build_collection_rows, palette_hex, ActiveDialog, ActiveTab, AppState, Collection,
    CollectionGroupKey, CollectionHeaderRow, CollectionItemRow, CollectionListRow,
    CollectionSortKey, CollectionStyleStore, DragCollectionPayload, DragItemsPayload, Library,
    LibraryView, MenuAction, PopupMenuItem, SavedSearchInfo, TagColor, TagCount,
};
use zn_ui_theme::{
    bidi::{auto_bidi, is_rtl},
    collection_folder_color, count_badge, elastic_viewport, sidebar_glow_layer, hot_call, icon, mix_hsla,
    parse_hex_color, with_alpha, ElasticScroll, ScrollEdges, TextInputEvent, ThemeTokens, WhenExt,
    ZnTextInput,
};

const TAG_LIMIT: usize = 500;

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
    searches_section_open: bool,
    groups_section_open: bool,
    split_drag: Option<(f32, f32)>,
    /// Scroll position and rubber-band stretch of the top pane (Library, Collections, ...).
    scroll: ScrollHandle,
    elastic: ElasticScroll,
    /// The same for the Tags pane.
    tags_scroll: ScrollHandle,
    tags_elastic: ElasticScroll,
}

impl Focusable for SidebarView {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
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
            .rounded(px(8.))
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

impl SidebarView {
    pub fn new(state: Entity<AppState>, cx: &mut Context<Self>) -> Self {
        cx.observe(&state, |_, _, cx| cx.notify()).detach();

        let tag_filter_input = cx.new(|cx| {
            ZnTextInput::new("Filter tags…", cx)
                .with_transparent_bg()
                .with_font_size(12.5)
        });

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
            searches_section_open: true,
            groups_section_open: true,
            split_drag: None,
            scroll: ScrollHandle::new(),
            elastic: ElasticScroll::new(),
            tags_scroll: ScrollHandle::new(),
            tags_elastic: ElasticScroll::new(),
        }
    }

    fn build_nav_targets(&self, st: &AppState) -> Vec<SidebarNavTarget> {
        let mut targets = Vec::new();
        if st.library_section_open {
            targets.push(SidebarNavTarget::Special(LibraryView::MyLibrary));
            targets.push(SidebarNavTarget::Special(LibraryView::Unfiled));
            targets.push(SidebarNavTarget::Special(LibraryView::Publications));
            targets.push(SidebarNavTarget::Special(LibraryView::Trash));
            targets.push(SidebarNavTarget::Special(LibraryView::Duplicates));
        }
        if self.searches_section_open {
            for s in &st.saved_searches {
                targets.push(SidebarNavTarget::SavedSearch(s.key.clone()));
            }
        }
        if st.collections_section_open {
            let rows = build_collection_rows(
                &st.collections,
                &st.collection_styles,
                &st.expanded_collections,
            );
            for row in rows {
                if let CollectionListRow::Item(item) = row {
                    targets.push(SidebarNavTarget::Collection(item.col.key));
                }
            }
        }
        if self.groups_section_open && st.libraries.len() > 1 {
            for lib in &st.libraries {
                if lib.id != 1 && !lib.removed {
                    targets.push(SidebarNavTarget::GroupLibrary(lib.id));
                }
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

        let mods = &ev.keystroke.modifiers;
        if mods.control || mods.alt || mods.platform {
            return;
        }

        match ev.keystroke.key.as_str() {
            "up" | "down" => {
                let delta: isize = if ev.keystroke.key == "up" { -1 } else { 1 };
                let next_target = {
                    let st = self.state.read(cx);
                    let targets = self.build_nav_targets(st);
                    let cur = Self::current_nav_target(st);
                    step_nav_target(&targets, &cur, delta)
                };
                if let Some(target) = next_target {
                    cx.stop_propagation();
                    self.state.update(cx, |st, cx| match target {
                        SidebarNavTarget::Special(view) => {
                            if st.library_id != 1 {
                                st.library_id = 1;
                                st.reload_all_sync();
                            }
                            st.set_view(view, cx);
                        }
                        SidebarNavTarget::SavedSearch(key) => {
                            st.set_view(LibraryView::SavedSearch(key), cx);
                        }
                        SidebarNavTarget::Collection(key) => {
                            st.set_view(LibraryView::Collection(key), cx);
                        }
                        SidebarNavTarget::GroupLibrary(lib_id) => {
                            st.library_id = lib_id;
                            st.view = LibraryView::MyLibrary;
                            st.active_tab = ActiveTab::Library;
                            st.reload_all_sync();
                            if let Some(first) = st.items.first().map(|i| i.key.clone()) {
                                st.selected_keys = vec![first.clone()];
                                st.primary_selected = Some(first);
                                st.focus_index = 0;
                            } else {
                                st.selected_keys.clear();
                                st.primary_selected = None;
                            }
                            st.load_selected_detail_sync();
                            cx.notify();
                        }
                    });
                }
            }
            "right" | "left" => {
                let expand = ev.keystroke.key == "right";
                let active_col = match &self.state.read(cx).view {
                    LibraryView::Collection(k) => Some(k.clone()),
                    _ => None,
                };
                if let Some(col_key) = active_col {
                    cx.stop_propagation();
                    self.state.update(cx, |st, cx| {
                        let has_children = st
                            .collections
                            .iter()
                            .any(|c| c.parent_key.as_deref() == Some(col_key.as_str()));
                        if has_children {
                            if expand {
                                st.expanded_collections.insert(col_key);
                            } else {
                                st.expanded_collections.remove(&col_key);
                            }
                            cx.notify();
                        }
                    });
                }
            }
            _ => {}
        }
    }

    fn on_split_move(&mut self, ev: &MouseMoveEvent, window: &mut Window, cx: &mut Context<Self>) {
        let Some((start_y, start_frac)) = self.split_drag else {
            return;
        };
        let avail_h = (f32::from(window.viewport_size().height) - 64.0).max(240.0);
        let dy = f32::from(ev.position.y) - start_y;
        let next = (start_frac + dy / avail_h).clamp(0.25, 0.80);
        self.state.update(cx, |st, cx| {
            st.collections_fraction = next;
            cx.notify();
        });
    }

    fn on_split_end(&mut self, _: &MouseUpEvent, _: &mut Window, cx: &mut Context<Self>) {
        if self.split_drag.take().is_some() {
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
        let stretch = self.elastic.frame(elastic_on, window, cx);
        let tags_stretch = self.tags_elastic.frame(elastic_on, window, cx);

        let snap = {
            let st = self.state.read(cx);
            SidebarSnapshot {
                library_id: st.library_id,
                view: st.view.clone(),
                library_section_open: st.library_section_open,
                collections_section_open: st.collections_section_open,
                tags_section_open: st.tags_section_open,
                tags_loading: st.tags_loading,
                collections_fraction: st.collections_fraction,
                show_auto_tags: st.show_auto_tags,
                duplicate_count: st.duplicate_count,
                saved_searches: st.saved_searches.clone(),
                collections: st.collections.clone(),
                expanded_collections: st.expanded_collections.clone(),
                collection_styles: st.collection_styles.clone(),
                libraries: st.libraries.clone(),
                tags: if st.tags_section_open {
                    st.visible_tags()
                } else {
                    Vec::new()
                },
                tag_colors: st.tag_colors.clone(),
                tag_filter: st.tag_filter.clone(),
                tag_search_query: st.tag_search_query.clone(),
            }
        };

        let group_libs: Vec<Library> = snap
            .libraries
            .iter()
            .filter(|l| l.id != 1 && !l.removed)
            .cloned()
            .collect();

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

        // LIBRARY section
        scroll_content = scroll_content.child(self.render_library_section(&snap, &theme, cx));

        // SAVED SEARCHES section (always visible so users can create saved searches with +)
        scroll_content = scroll_content.child(self.render_saved_searches_section(
            &snap.saved_searches,
            &snap.view,
            &theme,
            cx,
        ));

        // COLLECTIONS section (16px gap above)
        scroll_content = scroll_content.child(self.render_collections_section(
            &snap,
            &collection_rows,
            &theme,
            cx,
        ));

        // GROUP LIBRARIES section (if more than one library exists)
        if snap.libraries.len() > 1 && !group_libs.is_empty() {
            scroll_content = scroll_content.child(self.render_group_libraries_section(
                &group_libs,
                snap.library_id,
                &snap.view,
                &theme,
                cx,
            ));
        }

        let tags_fraction = (1.0 - snap.collections_fraction).clamp(0.20, 0.75);
        let handle_hover = theme.primary;
        let is_dragging_split = self.split_drag.is_some();

        // No card frame: like the old app the sidebar sits flush on the window background; the
        // gap between panes is the split handle in the library row.
        div()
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
            .on_mouse_up(MouseButton::Left, cx.listener(Self::on_split_end))
            .on_mouse_up_out(MouseButton::Left, cx.listener(Self::on_split_end))
            // Top scrollable pane (Library + Saved Searches + Collections + Groups)
            .child(elastic_viewport(&self.elastic, stretch, {
                let scroll = self.scroll.clone();
                move || ScrollEdges::of_handle(&scroll)
            }, scroll_content))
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
                            let cur_frac = this.state.read(cx).collections_fraction;
                            this.split_drag = Some((f32::from(ev.position.y), cur_frac));
                            cx.notify();
                        }),
                    )
                    .child(
                        div()
                            .w(px(36.))
                            .h(px(3.))
                            .rounded(px(2.))
                            .bg(if is_dragging_split {
                                handle_hover
                            } else {
                                theme.border_soft
                            }),
                    ),
            )
            // Bottom TAGS pane
            .child(self.render_tags_pane(&snap, tags_fraction, tags_stretch, &theme, cx))
    }

    fn render_library_section(
        &self,
        snap: &SidebarSnapshot,
        theme: &ThemeTokens,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let mut sec = div().flex().flex_col().w_full();

        sec = sec.child(section_header(
            "sidebar-hdr-library",
            "LIBRARY",
            None,
            snap.library_section_open,
            None,
            theme,
            cx.listener(|this, _, _, cx| {
                this.state.update(cx, |st, cx| {
                    st.library_section_open = !st.library_section_open;
                    st.save_prefs_now();
                    cx.notify();
                });
            }),
        ));

        if snap.library_section_open {
            let in_user_lib = snap.library_id == 1;
            sec = sec
                .child(self.render_special_row(
                    "nav-my-library",
                    "My Library",
                    "library",
                    in_user_lib && snap.view == LibraryView::MyLibrary,
                    None,
                    LibraryView::MyLibrary,
                    false,
                    theme,
                    cx,
                ))
                .child(self.render_special_row(
                    "nav-unfiled",
                    "Unfiled",
                    "inbox",
                    in_user_lib && snap.view == LibraryView::Unfiled,
                    None,
                    LibraryView::Unfiled,
                    false,
                    theme,
                    cx,
                ))
                .child(self.render_special_row(
                    "nav-publications",
                    "My Publications",
                    "book-user",
                    in_user_lib && snap.view == LibraryView::Publications,
                    None,
                    LibraryView::Publications,
                    false,
                    theme,
                    cx,
                ))
                .child(self.render_special_row(
                    "nav-trash",
                    "Trash",
                    "trash-2",
                    in_user_lib && snap.view == LibraryView::Trash,
                    None,
                    LibraryView::Trash,
                    true,
                    theme,
                    cx,
                ))
                .child(self.render_special_row(
                    "nav-duplicates",
                    "Duplicate Items",
                    "copy",
                    in_user_lib && snap.view == LibraryView::Duplicates,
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
        label: &'static str,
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

        let mut row = div()
            .id(id)
            .flex()
            .min_h(px(28.))
            .mb(px(1.))
            .w_full()
            .items_center()
            .gap(px(4.))
            .rounded(px(8.))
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
            .on_click(cx.listener(move |this, _, window, cx| {
                let view = target_view.clone();
                this.state.update(cx, |st, cx| {
                    if st.library_id != 1 {
                        st.library_id = 1;
                        st.reload_all_sync();
                    }
                    st.set_view(view, cx);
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
                    .child(label),
            );

        if let Some(n) = count {
            row = row.child(count_badge(n, theme));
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
                                label: "Empty Trash…".into(),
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
        searches: &[SavedSearchInfo],
        current_view: &LibraryView,
        theme: &ThemeTokens,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let hover_bg = with_alpha(theme.foreground, 0.05);
        let accent = theme.accent;
        let mut sec = div().flex().flex_col().w_full().mt(px(12.));

        let add_search_btn = div()
            .id("sidebar-new-saved-search-btn")
            .flex()
            .size(px(20.))
            .flex_none()
            .items_center()
            .justify_center()
            .rounded(px(6.))
            .cursor_pointer()
            .hover(move |s| s.bg(accent))
            .on_click(cx.listener(|this, _, _, cx| {
                this.state.update(cx, |st, cx| {
                    st.run_menu_action(MenuAction::OpenSavedSearchBuilder, cx);
                });
            }))
            .child(icon("plus", 15., theme.muted_foreground))
            .into_any_element();

        sec = sec.child(section_header(
            "sidebar-hdr-searches",
            "SAVED SEARCHES",
            None,
            self.searches_section_open,
            Some(add_search_btn),
            theme,
            cx.listener(|this, _, _, cx| {
                this.searches_section_open = !this.searches_section_open;
                cx.notify();
            }),
        ));

        if self.searches_section_open {
            if searches.is_empty() {
                sec = sec.child(
                    div()
                        .pl(px(24.))
                        .py(px(4.))
                        .text_size(px(12. * theme.scale))
                        .text_color(theme.muted_foreground)
                        .child("No saved searches"),
                );
            }
            for (idx, s) in searches.iter().enumerate() {
                let selected = *current_view == LibraryView::SavedSearch(s.key.clone());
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
                let key_menu = s.key.clone();
                let name_menu = s.name.clone();

                sec = sec.child(
                    div()
                        .id(("saved-search", idx))
                        .flex()
                        .min_h(px(28.))
                        .mb(px(1.))
                        .w_full()
                        .items_center()
                        .gap(px(6.))
                        .rounded(px(8.))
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
                        .on_click(cx.listener(move |this, _, window, cx| {
                            let k = key_click.clone();
                            this.state.update(cx, |st, cx| {
                                st.set_view(LibraryView::SavedSearch(k), cx);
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
                                        vec![
                                            PopupMenuItem::Action {
                                                label: "Edit Search…".into(),
                                                icon: Some("pencil".into()),
                                                shortcut: None,
                                                checked: false,
                                                danger: false,
                                                disabled: false,
                                                action: MenuAction::EditSavedSearch(k.clone()),
                                            },
                                            PopupMenuItem::Action {
                                                label: "Duplicate".into(),
                                                icon: Some("copy".into()),
                                                shortcut: None,
                                                checked: false,
                                                danger: false,
                                                disabled: false,
                                                action: MenuAction::DuplicateSavedSearch(k.clone()),
                                            },
                                            PopupMenuItem::Action {
                                                label: "Rename…".into(),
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
                                            PopupMenuItem::Separator,
                                            PopupMenuItem::Action {
                                                label: "Delete".into(),
                                                icon: Some("trash-2".into()),
                                                shortcut: None,
                                                checked: false,
                                                danger: true,
                                                disabled: false,
                                                action: MenuAction::DeleteSavedSearch(k),
                                            },
                                        ],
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
    ) -> impl IntoElement {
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
            .size(px(20.))
            .flex_none()
            .items_center()
            .justify_center()
            .rounded(px(6.))
            .cursor_pointer()
            .hover(move |s| s.bg(accent))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, ev: &MouseDownEvent, _window, cx| {
                    let pos = ev.position;
                    let mut items = vec![PopupMenuItem::Heading("Sort collections".into())];
                    for &k in CollectionSortKey::ALL {
                        items.push(PopupMenuItem::Action {
                            label: k.label().into(),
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
            .size(px(20.))
            .flex_none()
            .items_center()
            .justify_center()
            .rounded(px(6.))
            .cursor_pointer()
            .hover(move |s| s.bg(accent))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, ev: &MouseDownEvent, _window, cx| {
                    let pos = ev.position;
                    let mut items = vec![PopupMenuItem::Heading("Group collections".into())];
                    for &g in CollectionGroupKey::ALL {
                        items.push(PopupMenuItem::Action {
                            label: g.label().into(),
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
                        label: "New section…".into(),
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
            .size(px(20.))
            .flex_none()
            .items_center()
            .justify_center()
            .rounded(px(6.))
            .cursor_pointer()
            .hover(move |s| s.bg(accent))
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

        let mut sec = div().flex().flex_col().w_full().mt(px(16.));

        // Wrap COLLECTIONS header as a drop target for reparenting dragged collections to top level
        sec = sec.child(
            div()
                .id("sidebar-collections-root-drop")
                .rounded(px(8.))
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
                .child(section_header(
                    "sidebar-hdr-collections",
                    "COLLECTIONS",
                    None,
                    snap.collections_section_open,
                    Some(header_actions),
                    theme,
                    cx.listener(|this, _, _, cx| {
                        this.state.update(cx, |st, cx| {
                            st.collections_section_open = !st.collections_section_open;
                            st.save_prefs_now();
                            cx.notify();
                        });
                    }),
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
                        .child("No collections"),
                );
            } else {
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
                            sec = sec.child(self.render_collection_row(idx, item, snap, theme, cx));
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
        let id_click = hdr.id.clone();
        let section_for_menu = hdr.section.clone();

        let mut row = div()
            .id(("col-grp-hdr", idx))
            .flex()
            .min_h(px(24.))
            .w_full()
            .items_center()
            .gap(px(6.))
            .rounded(px(6.))
            .pl(px(6.))
            .pr(px(8.))
            .cursor_pointer()
            .when(add_top_gap, |d| d.mt(px(6.)))
            .hover(move |s| s.bg(hover_bg))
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
                let mut dot_col = parse_hex_color(hex).unwrap_or(theme.primary);
                if theme.dark {
                    dot_col = mix_hsla(dot_col, 0.25, rgb(0xFFFFFF).into());
                }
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
                                    label: "Rename section…".into(),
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
                                    label: "Delete section".into(),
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
        theme: &ThemeTokens,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let hover_bg = with_alpha(theme.foreground, 0.05);
        let col = &row.col;
        let selected = snap.view == LibraryView::Collection(col.key.clone());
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
            if theme.dark {
                mix_hsla(base, 0.25, rgb(0xFFFFFF).into())
            } else {
                base
            }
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
                        "chevron-right"
                    },
                    14.,
                    theme.muted_foreground,
                ));
        }

        let col_rtl = is_rtl(&col.name);
        let col_display_name = auto_bidi(&col.name);

        let mut body = div()
            .id(("col-row", idx))
            .flex()
            .flex_1()
            .min_w_0()
            .min_h(px(26.))
            .items_center()
            .gap(px(6.))
            .cursor_pointer()
            .on_click(cx.listener(move |this, _, window, cx| {
                let k = key_for_select.clone();
                this.state.update(cx, |st, cx| {
                    st.set_view(LibraryView::Collection(k), cx);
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
                    .when(col_rtl, |d| d.text_right())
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
                    .rounded(px(4.))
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
            .flex()
            .min_h(px(28.))
            .mb(px(1.))
            .w_full()
            .items_center()
            .gap(px(6.))
            .rounded(px(8.))
            .border_1()
            .pl(px(6. + row.depth as f32 * 14.))
            .pr(px(8.))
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
                        let mut menu = vec![
                            PopupMenuItem::Action {
                                label: if is_pinned {
                                    "Unpin".into()
                                } else {
                                    "Pin to top".into()
                                },
                                icon: Some(if is_pinned { "pin-off" } else { "pin" }.into()),
                                shortcut: None,
                                checked: false,
                                danger: false,
                                disabled: false,
                                action: MenuAction::TogglePinCollection(k.clone()),
                            },
                            PopupMenuItem::Action {
                                label: "Change colour…".into(),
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
                                label: "Change icon…".into(),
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
                                label: "Move to section…".into(),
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
                                label: "Move to top level".into(),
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
                            label: "New subcollection…".into(),
                            icon: Some("folder-plus".into()),
                            shortcut: None,
                            checked: false,
                            danger: false,
                            disabled: false,
                            action: MenuAction::OpenNewCollectionDialog(Some(k.clone())),
                        });
                        menu.push(PopupMenuItem::Action {
                            label: "Rename…".into(),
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
                            label: "Export collection…".into(),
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
                        menu.push(PopupMenuItem::Separator);
                        menu.push(PopupMenuItem::Action {
                            label: "Delete collection…".into(),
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
                            label: "Delete collection and items…".into(),
                            icon: Some("trash-2".into()),
                            shortcut: None,
                            checked: false,
                            danger: true,
                            disabled: false,
                            action: MenuAction::ConfirmDeleteCollectionAndItems { key: k, name: n },
                        });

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
        group_libs: &[Library],
        current_library_id: i64,
        current_view: &LibraryView,
        theme: &ThemeTokens,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let hover_bg = with_alpha(theme.foreground, 0.05);
        let mut sec = div().flex().flex_col().w_full().mt(px(16.));

        sec = sec.child(section_header(
            "sidebar-hdr-groups",
            "GROUP LIBRARIES",
            None,
            self.groups_section_open,
            None,
            theme,
            cx.listener(|this, _, _, cx| {
                this.groups_section_open = !this.groups_section_open;
                cx.notify();
            }),
        ));

        if self.groups_section_open {
            for (idx, lib) in group_libs.iter().enumerate() {
                let selected =
                    current_library_id == lib.id && *current_view == LibraryView::MyLibrary;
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
                let lib_id = lib.id;

                let mut row = div()
                    .id(("group-lib", idx))
                    .flex()
                    .min_h(px(28.))
                    .mb(px(1.))
                    .w_full()
                    .items_center()
                    .gap(px(6.))
                    .rounded(px(8.))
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
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.state.update(cx, |st, cx| {
                            st.library_id = lib_id;
                            st.view = LibraryView::MyLibrary;
                            st.active_tab = ActiveTab::Library;
                            st.reload_all_sync();
                            if let Some(first) = st.items.first().map(|i| i.key.clone()) {
                                st.selected_keys = vec![first.clone()];
                                st.primary_selected = Some(first);
                                st.focus_index = 0;
                            } else {
                                st.selected_keys.clear();
                                st.primary_selected = None;
                            }
                            st.load_selected_detail_sync();
                            cx.notify();
                        });
                        window.focus(&this.focus_handle, cx);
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

                if !lib.editable {
                    row = row.child(icon("lock", 12., theme.muted_foreground));
                }

                sec = sec.child(row);
            }
        }

        sec
    }

    fn render_tags_pane(
        &self,
        snap: &SidebarSnapshot,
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
            .size(px(20.))
            .flex_none()
            .items_center()
            .justify_center()
            .rounded(px(6.))
            .cursor_pointer()
            .hover(move |s| s.bg(accent))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, ev: &MouseDownEvent, _window, cx| {
                    let pos = ev.position;
                    let mut items = vec![PopupMenuItem::Action {
                        label: "Display Automatic".into(),
                        icon: None,
                        shortcut: None,
                        checked: show_auto,
                        danger: false,
                        disabled: false,
                        action: MenuAction::ToggleShowAutoTags,
                    }];
                    if has_filter {
                        items.push(PopupMenuItem::Action {
                            label: "Deselect All".into(),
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
                        label: "Delete Automatic Tags in This Library…".into(),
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
            "TAGS",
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

        // Active multi-tag AND filter chips with × and "Clear all"
        if !snap.tag_filter.is_empty() {
            let mut active_bar = div()
                .mb(px(6.))
                .flex()
                .flex_wrap()
                .items_center()
                .gap(px(4.))
                .w_full();
            for (idx, active_tag) in snap.tag_filter.iter().enumerate() {
                let t_rm = active_tag.clone();
                let dot = snap
                    .tag_colors
                    .get(active_tag)
                    .and_then(|c| parse_hex_color(&c.color));
                let mut chip = div()
                    .id(("active-tag-chip", idx))
                    .flex()
                    .h(px(22.))
                    .max_w_full()
                    .items_center()
                    .gap(px(4.))
                    .rounded_full()
                    .border_1()
                    .border_color(theme.primary_line)
                    .bg(theme.primary_tint)
                    .pl(px(8.))
                    .pr(px(5.))
                    .cursor_pointer()
                    .on_click(cx.listener(move |this, _, _, cx| {
                        let t = t_rm.clone();
                        this.state.update(cx, |st, cx| {
                            st.remove_tag_filter(&t, cx);
                        });
                    }));
                if let Some(c) = dot {
                    chip = chip.child(div().size(px(6.)).flex_none().rounded_full().bg(c));
                }
                chip = chip
                    .child(
                        div()
                            .max_w(px(140.))
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .text_ellipsis()
                            .text_size(px(11. * theme.scale))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(theme.primary_deep)
                            .when(is_rtl(active_tag), |d| d.text_right())
                            .child(auto_bidi(active_tag)),
                    )
                    .child(icon("x", 10., theme.primary_deep));
                active_bar = active_bar.child(chip);
            }
            let hover_clear = with_alpha(theme.foreground, 0.06);
            active_bar = active_bar.child(
                div()
                    .id("sidebar-tags-clear-all")
                    .flex()
                    .h(px(22.))
                    .items_center()
                    .rounded_full()
                    .px(px(7.))
                    .cursor_pointer()
                    .hover(move |s| s.bg(hover_clear))
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.state.update(cx, |st, cx| {
                            st.run_menu_action(MenuAction::ClearTagFilter, cx);
                        });
                    }))
                    .child(
                        div()
                            .text_size(px(11. * theme.scale))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(theme.muted_foreground)
                            .child("Clear all"),
                    ),
            );
            pane = pane.child(active_bar);
        }

        // Tag filter input row
        let mut search_bar = div()
            .mb(px(6.))
            .flex()
            .h(px(26.))
            .flex_none()
            .w_full()
            .items_center()
            .gap(px(6.))
            .rounded(px(6.))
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

        // Filter & sort tags: colored tags first in position order, then alphabetical
        let query = snap.tag_search_query.trim().to_ascii_lowercase();
        let mut filtered: Vec<&TagCount> = snap
            .tags
            .iter()
            .filter(|t| query.is_empty() || t.tag.to_ascii_lowercase().contains(&query))
            .collect();
        // The lower-case name is built once per tag, not once per comparison (a library can
        // have tens of thousands of tags and this runs on every frame).
        filtered.sort_by_cached_key(|t| {
            let position = snap
                .tag_colors
                .get(&t.tag)
                .map(|c| c.position)
                .unwrap_or(usize::MAX);
            (position, t.tag.to_ascii_lowercase())
        });

        let total_filtered = filtered.len();
        let mut shown: Vec<TagCount> = filtered.into_iter().take(TAG_LIMIT).cloned().collect();
        let shown_set: HashSet<String> = shown.iter().map(|t| t.tag.clone()).collect();
        for active_tag in &snap.tag_filter {
            if !shown_set.contains(active_tag) {
                shown.insert(
                    0,
                    TagCount {
                        tag: active_tag.clone(),
                        count: 0,
                    },
                );
            }
        }

        let hover_ring = with_alpha(theme.primary, 0.5);
        let mut wrap = div().flex().flex_wrap().items_start().gap(px(4.)).w_full();

        if shown.is_empty() {
            wrap = wrap.child(
                div()
                    .px(px(4.))
                    .py(px(2.))
                    .text_size(px(12. * theme.scale))
                    .text_color(theme.muted_foreground)
                    .child(if snap.tags_loading {
                        "Loading tags…"
                    } else if snap.tags.is_empty() {
                        "No tags"
                    } else {
                        "No matching tags"
                    }),
            );
        } else {
            for (idx, tag) in shown.iter().enumerate() {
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

                let mut pill = div()
                    .id(("tag-pill", idx))
                    .flex()
                    .flex_none()
                    .h(px(24.))
                    .max_w_full()
                    .items_center()
                    .gap(px(5.))
                    .rounded_full()
                    .border_1()
                    .px(px(10.))
                    .cursor_pointer()
                    .when(active, |d| {
                        d.bg(theme.primary_tint).border_color(theme.primary_line)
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
                                label: "Assign Color (1–9)…".into(),
                                icon: Some("palette".into()),
                                shortcut: None,
                                checked: false,
                                danger: false,
                                disabled: false,
                                action: MenuAction::OpenTagColorPicker(t.clone()),
                            }];
                            if has_color {
                                items.push(PopupMenuItem::Action {
                                    label: "Remove colour".into(),
                                    icon: Some("circle-slash".into()),
                                    shortcut: None,
                                    checked: false,
                                    danger: false,
                                    disabled: false,
                                    action: MenuAction::RemoveTagColor(t.clone()),
                                });
                            }
                            items.push(PopupMenuItem::Action {
                                label: "Rename Tag…".into(),
                                icon: Some("pencil".into()),
                                shortcut: None,
                                checked: false,
                                danger: false,
                                disabled: false,
                                action: MenuAction::OpenRenameTagDialog(t.clone()),
                            });
                            items.push(PopupMenuItem::Action {
                                label: "Merge into Tag…".into(),
                                icon: Some("git-merge".into()),
                                shortcut: None,
                                checked: false,
                                danger: false,
                                disabled: false,
                                action: MenuAction::OpenMergeTagDialog(t.clone()),
                            });
                            items.push(PopupMenuItem::Separator);
                            items.push(PopupMenuItem::Action {
                                label: "Delete Tag…".into(),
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

                if let Some(c) = dot_color {
                    pill = pill.child(div().size(px(7.)).flex_none().rounded_full().bg(c));
                }

                pill = pill.child(
                    div()
                        .max_w(px(200.))
                        .overflow_hidden()
                        .whitespace_nowrap()
                        .text_ellipsis()
                        .text_size(px(12. * theme.scale))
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
                        .when(is_rtl(&tag.tag), |d| d.text_right())
                        .child(auto_bidi(&tag.tag)),
                );

                if let Some(slot) = slot_num {
                    pill = pill.child(
                        div()
                            .flex_none()
                            .text_size(px(10. * theme.scale))
                            .font_family(theme.font_mono.clone())
                            .text_color(theme.muted_foreground)
                            .child(slot.to_string()),
                    );
                }

                wrap = wrap.child(pill);
            }

            if total_filtered > TAG_LIMIT {
                wrap = wrap.child(
                    div()
                        .flex()
                        .h(px(24.))
                        .items_center()
                        .px(px(6.))
                        .text_size(px(12. * theme.scale))
                        .text_color(theme.muted_foreground)
                        .child(format!("+ {} more", total_filtered - TAG_LIMIT)),
                );
            }
        }

        pane.child(elastic_viewport(
            &self.tags_elastic,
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
    label: &'static str,
    leading_icon: Option<&'static str>,
    open: bool,
    action: Option<gpui::AnyElement>,
    theme: &ThemeTokens,
    on_toggle: impl Fn(&gpui::ClickEvent, &mut Window, &mut gpui::App) + 'static,
) -> impl IntoElement {
    let hover_bg = theme.border_soft;
    let mut toggle = div()
        .id(id)
        .flex()
        .flex_1()
        .min_w_0()
        .overflow_hidden()
        .items_center()
        .gap(px(5.))
        .pl(px(8.))
        .pr(px(4.))
        .py(px(4.))
        .cursor_pointer()
        .on_click(on_toggle)
        .child(icon(
            if open {
                "chevron-down"
            } else {
                "chevron-right"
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
            .whitespace_nowrap()
            .child(label),
    );

    let mut row = div()
        .flex()
        .flex_none()
        .min_h(px(26.))
        .mb(px(4.))
        .w_full()
        .min_w_0()
        .items_center()
        .justify_between()
        .gap(px(4.))
        .rounded(px(8.))
        .pr(px(4.))
        .hover(move |s| s.bg(hover_bg))
        .child(toggle);

    if let Some(act) = action {
        row = row.child(act);
    }

    row
}

struct SidebarSnapshot {
    library_id: i64,
    view: LibraryView,
    library_section_open: bool,
    collections_section_open: bool,
    tags_section_open: bool,
    tags_loading: bool,
    collections_fraction: f32,
    show_auto_tags: bool,
    duplicate_count: i64,
    saved_searches: Vec<SavedSearchInfo>,
    collections: Vec<Collection>,
    expanded_collections: HashSet<String>,
    collection_styles: CollectionStyleStore,
    libraries: Vec<Library>,
    tags: Vec<TagCount>,
    tag_colors: HashMap<String, TagColor>,
    tag_filter: Vec<String>,
    tag_search_query: String,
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
}
