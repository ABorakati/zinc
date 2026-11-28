use std::collections::{HashMap, HashSet};

use gpui::{
    AppContext, Context, Entity, FontWeight, Hsla, InteractiveElement, IntoElement, MouseButton,
    MouseDownEvent, ParentElement, Render, StatefulInteractiveElement, Styled, Window, div, px,
    relative,
};
use zn_ui_state::{
    ActiveDialog, ActiveTab, AppState, Collection, DragItemsPayload, Library, LibraryView,
    MenuAction, PopupMenuItem, SavedSearchInfo, TagColor, TagCount,
};
use zn_ui_theme::{
    TextInputEvent, ThemeTokens, WhenExt, ZnTextInput, collection_folder_color, count_badge,
    hot_call, icon, parse_hex_color, with_alpha,
};

use crate::RemoveTagColorTarget;

const TAG_LIMIT: usize = 500;

pub struct SidebarView {
    state: Entity<AppState>,
    tag_filter_input: Entity<ZnTextInput>,
    searches_section_open: bool,
    groups_section_open: bool,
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
            |this, _input, event: &TextInputEvent, cx| match event {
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
            },
        )
        .detach();

        Self {
            state,
            tag_filter_input,
            searches_section_open: true,
            groups_section_open: true,
        }
    }

    fn render_inner(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let theme = cx.global::<ThemeTokens>().clone();

        let snap = {
            let st = self.state.read(cx);
            SidebarSnapshot {
                library_id: st.library_id,
                view: st.view.clone(),
                library_section_open: st.library_section_open,
                collections_section_open: st.collections_section_open,
                tags_section_open: st.tags_section_open,
                collections_fraction: st.collections_fraction,
                show_auto_tags: st.show_auto_tags,
                duplicate_count: st.duplicate_count,
                saved_searches: st.saved_searches.clone(),
                collections: st.collections.clone(),
                expanded_collections: st.expanded_collections.clone(),
                libraries: st.libraries.clone(),
                tags: st.tags.clone(),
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

        let flat_collections = flatten_collections(&snap.collections, &snap.expanded_collections);

        let mut scroll_content = div()
            .id("sidebar-scroll")
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .w_full()
            .overflow_y_scroll()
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
            &flat_collections,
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

        let tags_fraction = (1.0 - snap.collections_fraction).clamp(0.20, 0.70);

        div()
            .flex()
            .flex_col()
            .h_full()
            .w_full()
            .min_h_0()
            .px(px(10.))
            .pt(px(6.))
            .pb(px(4.))
            .bg(theme.canvas)
            .font_family(theme.font_sans.clone())
            // Top scrollable pane (Library + Saved Searches + Collections + Groups)
            .child(scroll_content)
            // 12px split handle / divider between Collections and Tags
            .child(
                div()
                    .flex()
                    .h(px(12.))
                    .w_full()
                    .flex_none()
                    .items_center()
                    .justify_center()
                    .child(
                        div()
                            .w(px(36.))
                            .h(px(3.))
                            .rounded(px(2.))
                            .bg(theme.border_soft),
                    ),
            )
            // Bottom TAGS pane
            .child(self.render_tags_pane(&snap, tags_fraction, &theme, cx))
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
            .on_click(cx.listener(move |this, _, _, cx| {
                let view = target_view.clone();
                this.state.update(cx, |st, cx| {
                    if st.library_id != 1 {
                        st.library_id = 1;
                        st.reload_all_sync();
                    }
                    st.set_view(view, cx);
                });
            }))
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
                let key = s.key.clone();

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
                        .on_click(cx.listener(move |this, _, _, cx| {
                            let k = key.clone();
                            this.state.update(cx, |st, cx| {
                                st.set_view(LibraryView::SavedSearch(k), cx);
                            });
                        }))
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
                                .child(s.name.clone()),
                        ),
                );
            }
        }

        sec
    }

    fn render_collections_section(
        &self,
        snap: &SidebarSnapshot,
        flat_collections: &[FlatCollectionRow],
        theme: &ThemeTokens,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let hover_bg = with_alpha(theme.foreground, 0.05);
        let accent = theme.accent;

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
            .child(icon("plus", 15., theme.muted_foreground))
            .into_any_element();

        let mut sec = div().flex().flex_col().w_full().mt(px(16.));

        sec = sec.child(section_header(
            "sidebar-hdr-collections",
            "COLLECTIONS",
            None,
            snap.collections_section_open,
            Some(add_btn),
            theme,
            cx.listener(|this, _, _, cx| {
                this.state.update(cx, |st, cx| {
                    st.collections_section_open = !st.collections_section_open;
                    cx.notify();
                });
            }),
        ));

        if snap.collections_section_open {
            if flat_collections.is_empty() {
                sec = sec.child(
                    div()
                        .pl(px(24.))
                        .py(px(4.))
                        .text_size(px(12. * theme.scale))
                        .text_color(theme.muted_foreground)
                        .child("No collections"),
                );
            } else {
                for (idx, row) in flat_collections.iter().enumerate() {
                    let col = &row.col;
                    let selected = snap.view == LibraryView::Collection(col.key.clone());
                    let expanded = snap.expanded_collections.contains(&col.key);
                    let folder_icon = if expanded || selected {
                        "folder-open-filled"
                    } else {
                        "folder-filled"
                    };
                    let tint = collection_folder_color(&col.key, theme.dark);
                    let label_color = if selected {
                        theme.primary_deep
                    } else {
                        with_alpha(theme.foreground, 0.9)
                    };

                    let key_for_toggle = col.key.clone();
                    let key_for_select = col.key.clone();
                    let key_for_drop = col.key.clone();
                    let key_for_menu = col.key.clone();
                    let name_for_menu = col.name.clone();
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

                    let mut body = div()
                        .id(("col-row", idx))
                        .flex()
                        .flex_1()
                        .min_w_0()
                        .min_h(px(26.))
                        .items_center()
                        .gap(px(6.))
                        .cursor_pointer()
                        .on_click(cx.listener(move |this, _, _, cx| {
                            let k = key_for_select.clone();
                            this.state.update(cx, |st, cx| {
                                st.set_view(LibraryView::Collection(k), cx);
                            });
                        }))
                        .child(icon(folder_icon, 15., tint))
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
                                .child(col.name.clone()),
                        );

                    if col.item_count > 0 {
                        body = body.child(count_badge(col.item_count, theme));
                    }

                    sec = sec.child(
                        div()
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
                            .drag_over::<DragItemsPayload>(move |style, _payload, _window, _cx| {
                                style.bg(drop_bg).border_color(drop_border)
                            })
                            .on_drop::<DragItemsPayload>(cx.listener(
                                move |this, payload: &DragItemsPayload, _window, cx| {
                                    let k = key_for_drop.clone();
                                    this.state.update(cx, |st, cx| {
                                        st.add_items_to_collection(&payload.keys, &k, cx);
                                    });
                                },
                            ))
                            .on_mouse_down(
                                MouseButton::Right,
                                cx.listener(move |this, ev: &MouseDownEvent, _window, cx| {
                                    let pos = ev.position;
                                    let k = key_for_menu.clone();
                                    let n = name_for_menu.clone();
                                    this.state.update(cx, |st, cx| {
                                        st.open_popup_menu(
                                            pos,
                                            200.,
                                            vec![
                                                PopupMenuItem::Action {
                                                    label: "New Subcollection…".into(),
                                                    icon: Some("folder-plus".into()),
                                                    shortcut: None,
                                                    checked: false,
                                                    danger: false,
                                                    disabled: false,
                                                    action: MenuAction::OpenNewCollectionDialog(
                                                        Some(k.clone()),
                                                    ),
                                                },
                                                PopupMenuItem::Action {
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
                                                },
                                                PopupMenuItem::Separator,
                                                PopupMenuItem::Action {
                                                    label: "Delete Collection…".into(),
                                                    icon: Some("trash-2".into()),
                                                    shortcut: None,
                                                    checked: false,
                                                    danger: true,
                                                    disabled: false,
                                                    action: MenuAction::ConfirmDeleteCollection {
                                                        key: k,
                                                        name: n,
                                                    },
                                                },
                                            ],
                                            cx,
                                        );
                                    });
                                }),
                            )
                            .child(chevron_slot)
                            .child(body),
                    );
                }
            }
        }

        sec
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
                let selected = current_library_id == lib.id && *current_view == LibraryView::MyLibrary;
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
                    .on_click(cx.listener(move |this, _, _, cx| {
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
                    }))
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
                            .child(lib.name.clone()),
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
                        label: "Show Automatic".into(),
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
                    st.tags_section_open = !st.tags_section_open;
                    cx.notify();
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
            .child(div().flex_1().min_w_0().child(self.tag_filter_input.clone()));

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
        filtered.sort_by(|a, b| {
            let pa = snap
                .tag_colors
                .get(&a.tag)
                .map(|c| c.position)
                .unwrap_or(usize::MAX);
            let pb = snap
                .tag_colors
                .get(&b.tag)
                .map(|c| c.position)
                .unwrap_or(usize::MAX);
            pa.cmp(&pb)
                .then_with(|| a.tag.to_ascii_lowercase().cmp(&b.tag.to_ascii_lowercase()))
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
                    .child(if snap.tags.is_empty() {
                        "No tags"
                    } else {
                        "No matching tags"
                    }),
            );
        } else {
            for (idx, tag) in shown.iter().enumerate() {
                let active = snap.tag_filter.iter().any(|t| t == &tag.tag);
                let dot_color = snap
                    .tag_colors
                    .get(&tag.tag)
                    .and_then(|c| parse_hex_color(&c.color));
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
                    .gap(px(6.))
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
                            cx.set_global(RemoveTagColorTarget(Some(t.clone())));
                            let mut items = vec![PopupMenuItem::Action {
                                label: "Assign Colour…".into(),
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
                                    action: MenuAction::Noop,
                                });
                            }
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
                                st.open_popup_menu(pos, 195., items, cx);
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
                        .child(tag.tag.clone()),
                );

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

        pane.child(
            div()
                .id("sidebar-tags-scroll")
                .flex_1()
                .min_h_0()
                .w_full()
                .overflow_y_scroll()
                .pr(px(4.))
                .pb(px(6.))
                .child(wrap),
        )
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
        .items_center()
        .gap(px(6.))
        .px(px(10.))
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
            .text_size(px(11. * theme.scale))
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
        .items_center()
        .justify_between()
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
    collections_fraction: f32,
    show_auto_tags: bool,
    duplicate_count: i64,
    saved_searches: Vec<SavedSearchInfo>,
    collections: Vec<Collection>,
    expanded_collections: HashSet<String>,
    libraries: Vec<Library>,
    tags: Vec<TagCount>,
    tag_colors: HashMap<String, TagColor>,
    tag_filter: Vec<String>,
    tag_search_query: String,
}

struct FlatCollectionRow {
    col: Collection,
    depth: usize,
    has_children: bool,
}

fn flatten_collections(
    collections: &[Collection],
    expanded: &HashSet<String>,
) -> Vec<FlatCollectionRow> {
    let known_keys: HashSet<&str> = collections.iter().map(|c| c.key.as_str()).collect();
    let mut children_map: HashMap<Option<&str>, Vec<&Collection>> = HashMap::new();

    for c in collections {
        let parent = c
            .parent_key
            .as_deref()
            .filter(|pk| known_keys.contains(pk) && *pk != c.key.as_str());
        children_map.entry(parent).or_default().push(c);
    }

    let mut out = Vec::with_capacity(collections.len());
    let mut visited = HashSet::new();

    fn walk<'a>(
        parent: Option<&'a str>,
        depth: usize,
        children_map: &HashMap<Option<&'a str>, Vec<&'a Collection>>,
        expanded: &HashSet<String>,
        visited: &mut HashSet<&'a str>,
        out: &mut Vec<FlatCollectionRow>,
    ) {
        if depth > 32 {
            return;
        }
        let Some(list) = children_map.get(&parent) else {
            return;
        };
        for col in list {
            if !visited.insert(col.key.as_str()) {
                continue;
            }
            let has_children = children_map
                .get(&Some(col.key.as_str()))
                .is_some_and(|v| !v.is_empty());
            out.push(FlatCollectionRow {
                col: (*col).clone(),
                depth,
                has_children,
            });
            if has_children && expanded.contains(&col.key) {
                walk(
                    Some(col.key.as_str()),
                    depth + 1,
                    children_map,
                    expanded,
                    visited,
                    out,
                );
            }
        }
    }

    walk(None, 0, &children_map, expanded, &mut visited, &mut out);
    out
}
