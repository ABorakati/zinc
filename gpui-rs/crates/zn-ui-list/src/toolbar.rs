use gpui::{
    App, ClickEvent, Context, Div, Entity, FontWeight, InteractiveElement, IntoElement,
    ParentElement, SharedString, StatefulInteractiveElement, Styled, Window, div, px,
};
use zn_ui_state::{ActiveDialog, AppState, GroupBy, LibraryView, MenuAction, SortLevel, ViewMode};
use zn_ui_theme::{
    ThemeTokens, WhenExt, ZnTextInput, format_number, icon, mix_hsla, pressable, spinner,
    v_divider, with_alpha,
};

use crate::ItemsPaneView;
use crate::menus::{
    add_menu, add_sort_level_menu, group_by_menu, quick_search_mode_menu, sort_level_menu,
    tools_menu,
};

pub fn render_toolbar(
    state: &Entity<AppState>,
    search_input: &Entity<ZnTextInput>,
    theme: &ThemeTokens,
    cx: &Context<ItemsPaneView>,
) -> Div {
    let st = state.read(cx);
    let qmode = st.qmode;
    let has_query = !st.filter_query.is_empty();
    let search_pending = st.search_pending;
    let view_mode = st.view_mode;

    let hover_wash = with_alpha(theme.foreground, 0.05);
    let primary_hover = with_alpha(theme.primary, 0.90);

    // QuickSearchMode inline trigger
    let state_qm = state.clone();
    let qmode_btn = div()
        .id("toolbar-qmode-btn")
        .flex()
        .flex_none()
        .h(px(30.))
        .ml(px(3.))
        .pl(px(10.))
        .pr(px(6.))
        .items_center()
        .gap(px(4.))
        .rounded(px(6.))
        .cursor_pointer()
        .on_click(move |ev: &ClickEvent, _w: &mut Window, cx: &mut App| {
            let items = quick_search_mode_menu(qmode);
            state_qm.update(cx, |st, cx| {
                st.open_popup_menu(ev.position(), 204., items, cx);
            });
        })
        .child(
            div()
                .text_size(px(12. * theme.scale))
                .font_weight(FontWeight::MEDIUM)
                .text_color(theme.muted_foreground)
                .whitespace_nowrap()
                .child(qmode.label()),
        )
        .child(icon("chevron-down", 13., theme.muted_foreground));
    let qmode_btn = pressable(qmode_btn, theme, hover_wash, false);

    // SearchBox
    let mut search_box = div()
        .flex()
        .flex_1()
        .min_w(px(170.))
        .h(px(36.))
        .rounded(px(8.))
        .bg(theme.muted)
        .items_center()
        .overflow_hidden()
        .child(qmode_btn)
        .child(v_divider(18., theme).ml(px(6.)).mr(px(10.)))
        .child(icon("search", 15., theme.muted_foreground))
        .child(
            div()
                .flex()
                .flex_1()
                .min_w_0()
                .h_full()
                .items_center()
                .pl(px(8.))
                .pr(px(if has_query { 4. } else { 12. }))
                .child(search_input.clone()),
        );

    // Shown from the first keystroke until the results are in, so a short wait looks intended.
    if search_pending {
        search_box = search_box.child(
            div()
                .id("toolbar-search-busy")
                .flex()
                .flex_none()
                .size(px(24.))
                .items_center()
                .justify_center()
                .child(spinner(14., theme.muted_foreground)),
        );
    }

    if has_query {
        let state_clr = state.clone();
        let input_clr = search_input.clone();
        search_box = search_box.child(pressable(
            div()
                .id("toolbar-search-clear")
                .flex()
                .flex_none()
                .size(px(24.))
                .mr(px(6.))
                .items_center()
                .justify_center()
                .rounded(px(5.))
                .cursor_pointer()
                .on_click(move |_: &ClickEvent, _w: &mut Window, cx: &mut App| {
                    input_clr.update(cx, |inp, cx| inp.set_text("", cx));
                    state_clr.update(cx, |st, cx| {
                        if !st.filter_query.is_empty() {
                            st.set_filter_query(String::new(), cx);
                        }
                    });
                })
                .child(icon("x", 13., theme.muted_foreground)),
            theme,
            hover_wash,
            false,
        ));
    }

    // ViewToggle (List / Classic)
    let view_toggle = div()
        .flex()
        .flex_none()
        .items_center()
        .rounded(px(8.))
        .bg(theme.muted)
        .p(px(3.))
        .child(view_pill(
            "view-toggle-cards",
            "layout-list",
            "List",
            view_mode == ViewMode::Cards,
            ViewMode::Cards,
            state,
            theme,
        ))
        .child(view_pill(
            "view-toggle-table",
            "table-2",
            "Classic",
            view_mode == ViewMode::Table,
            ViewMode::Table,
            state,
            theme,
        ));

    // Tools icon button
    let state_tools = state.clone();
    let tools_btn = div()
        .id("toolbar-tools-btn")
        .flex()
        .flex_none()
        .size(px(32.))
        .items_center()
        .justify_center()
        .rounded(px(8.))
        .cursor_pointer()
        .on_click(move |ev: &ClickEvent, _w: &mut Window, cx: &mut App| {
            state_tools.update(cx, |st, cx| {
                let items = tools_menu(st);
                st.open_popup_menu(ev.position(), 272., items, cx);
            });
        })
        .child(icon("wrench", 16., theme.muted_foreground));
    let tools_btn = pressable(tools_btn, theme, hover_wash, false);

    // Primary Add button
    let state_add = state.clone();
    let add_btn = div()
        .id("toolbar-add-btn")
        .flex()
        .flex_none()
        .h(px(36.))
        .items_center()
        .gap(px(6.))
        .rounded(px(8.))
        .bg(theme.primary)
        .px(px(14.))
        .shadow(theme.primary_shadow())
        .cursor_pointer()
        .on_click(move |ev: &ClickEvent, _w: &mut Window, cx: &mut App| {
            let items = add_menu();
            state_add.update(cx, |st, cx| {
                st.open_popup_menu(ev.position(), 244., items, cx);
            });
        })
        .child(icon("plus", 14., theme.primary_foreground))
        .child(
            div()
                .text_size(px(13. * theme.scale))
                .font_weight(FontWeight::MEDIUM)
                .text_color(theme.primary_foreground)
                .whitespace_nowrap()
                .child("Add"),
        );
    let add_btn = pressable(add_btn, theme, primary_hover, false);

    div()
        .flex()
        .flex_none()
        .w_full()
        .items_center()
        .border_b_1()
        .border_color(theme.border_soft)
        .px(px(16.))
        .pt(px(14.))
        .pb(px(10.))
        .gap(px(10.))
        .child(search_box)
        .child(view_toggle)
        .child(tools_btn)
        .child(add_btn)
}

fn view_pill(
    id: &'static str,
    icon_name: &'static str,
    label: &'static str,
    active: bool,
    target: ViewMode,
    state: &Entity<AppState>,
    theme: &ThemeTokens,
) -> impl gpui::IntoElement {
    let fg = if active {
        theme.foreground
    } else {
        theme.muted_foreground
    };
    let state_c = state.clone();
    let hover_bg = if active {
        theme.background
    } else {
        with_alpha(theme.foreground, 0.05)
    };

    pressable(
    div()
        .id(id)
        .flex()
        .flex_none()
        .h(px(30.))
        .items_center()
        .gap(px(6.))
        .rounded(px(6.))
        .px(px(10.))
        .cursor_pointer()
        .when(active, |d| {
            d.bg(theme.background).shadow(theme.sm_shadow())
        })
        .on_click(move |_: &ClickEvent, _w: &mut Window, cx: &mut App| {
            state_c.update(cx, |st, cx| st.set_view_mode(target, cx));
        })
        .child(icon(icon_name, 14., fg))
        .child(
            div()
                .text_size(px(13. * theme.scale))
                .font_weight(if active {
                    FontWeight::MEDIUM
                } else {
                    FontWeight::NORMAL
                })
                .text_color(fg)
                .whitespace_nowrap()
                .child(label),
        ),
        theme,
        hover_bg,
        false,
    )
}

pub fn render_sort_bar(
    state: &Entity<AppState>,
    theme: &ThemeTokens,
    cx: &Context<ItemsPaneView>,
) -> Div {
    let st = state.read(cx);
    let group_by = st.group_by;
    let sort_levels = st.sort_levels.clone();
    let total = st.total_items;
    let selected_count = st.selected_keys.len();
    let is_cards = st.view_mode == ViewMode::Cards;

    let hover_accent = with_alpha(theme.accent, 0.60);
    let hover_wash = with_alpha(theme.foreground, 0.05);

    // GroupChip
    let group_none = group_by == GroupBy::None;
    let state_grp = state.clone();
    let group_chip = div()
        .id("sortbar-group-chip")
        .flex()
        .flex_none()
        .h(px(26.))
        .items_center()
        .gap(px(4.))
        .rounded_full()
        .border_1()
        .px(px(10.))
        .cursor_pointer()
        .when(group_none, |d| d.border_color(theme.border).bg(theme.card))
        .when(!group_none, |d| {
            d.border_color(with_alpha(theme.primary, 0.25))
                .bg(with_alpha(theme.primary, 0.10))
        })
        .on_click(move |ev: &ClickEvent, _w: &mut Window, cx: &mut App| {
            let items = group_by_menu(group_by);
            state_grp.update(cx, |st, cx| {
                st.open_popup_menu(ev.position(), 180., items, cx);
            });
        })
        .child(
            div()
                .text_size(px(12. * theme.scale))
                .font_weight(FontWeight::MEDIUM)
                .text_color(if group_none {
                    with_alpha(theme.foreground, 0.80)
                } else {
                    theme.primary
                })
                .whitespace_nowrap()
                .child(group_by.label()),
        )
        .child(icon(
            "chevron-down",
            12.,
            with_alpha(
                if group_none {
                    theme.foreground
                } else {
                    theme.primary
                },
                0.70,
            ),
        ));
    let group_chip = pressable(
        group_chip,
        theme,
        if group_none {
            theme.accent
        } else {
            with_alpha(theme.primary, 0.16)
        },
        true,
    );

    // LevelChips
    let mut bar = div()
        .flex()
        .flex_none()
        .w_full()
        .items_center()
        .gap(px(8.))
        .border_b_1()
        .border_color(theme.border)
        .px(px(20.))
        .py(px(6.))
        .overflow_hidden()
        // Group label
        .child(
            div()
                .flex()
                .flex_none()
                .items_center()
                .gap(px(6.))
                .child(icon("layout-panel-top", 14., theme.muted_foreground))
                .child(
                    div()
                        .text_size(px(12. * theme.scale))
                        .text_color(theme.muted_foreground)
                        .whitespace_nowrap()
                        .child("Group"),
                ),
        )
        .child(group_chip)
        .child(v_divider(16., theme).mx(px(2.)))
        // Sort label
        .child(
            div()
                .flex()
                .flex_none()
                .items_center()
                .gap(px(6.))
                .child(icon("arrow-down-up", 14., theme.muted_foreground))
                .child(
                    div()
                        .text_size(px(12. * theme.scale))
                        .text_color(theme.muted_foreground)
                        .whitespace_nowrap()
                        .child("Sort"),
                ),
        );

    let level_count = sort_levels.len();
    for (idx, level) in sort_levels.iter().enumerate() {
        if idx > 0 {
            bar = bar.child(
                div()
                    .flex_none()
                    .text_size(px(12. * theme.scale))
                    .text_color(theme.muted_foreground)
                    .child("›"),
            );
        }

        let locked = idx == 0 && group_by != GroupBy::None;
        let removable = !locked && level_count > 1;
        let key = level.key.clone();
        let dir = level.dir;

        let mut field_part = div()
            .id(("sort-level-field", idx))
            .flex()
            .h_full()
            .items_center()
            .gap(px(6.))
            .pl(px(10.))
            .pr(px(4.))
            .child(
                div()
                    .text_size(px(12. * theme.scale))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(with_alpha(theme.foreground, 0.90))
                    .child(format!("{}", idx + 1)),
            )
            .child(
                div()
                    .text_size(px(12. * theme.scale))
                    .text_color(with_alpha(theme.foreground, 0.90))
                    .whitespace_nowrap()
                    .child(SortLevel::key_label(&key)),
            );

        if !locked {
            let state_lv = state.clone();
            let key_c = key.clone();
            field_part = field_part
                .cursor_pointer()
                .hover(move |s| s.bg(hover_accent))
                .on_click(move |ev: &ClickEvent, _w: &mut Window, cx: &mut App| {
                    let items = sort_level_menu(idx, &key_c, removable);
                    state_lv.update(cx, |st, cx| {
                        st.open_popup_menu(ev.position(), 208., items, cx);
                    });
                });
        }

        let state_dir = state.clone();
        let key_dir = key.clone();
        let dir_part = div()
            .id(("sort-level-dir", idx))
            .flex()
            .flex_none()
            .h_full()
            .min_w(px(24.))
            .items_center()
            .justify_center()
            .pl(px(4.))
            .pr(px(10.))
            .cursor_pointer()
            .hover(move |s| s.bg(hover_accent))
            .on_click(move |_: &ClickEvent, _w: &mut Window, cx: &mut App| {
                let next_dir = dir.flip();
                state_dir.update(cx, |st, cx| {
                    st.run_menu_action(
                        MenuAction::SetSortLevel {
                            index: idx,
                            key: key_dir.clone(),
                            dir: next_dir,
                        },
                        cx,
                    );
                });
            })
            .child(
                div()
                    .text_size(px(12. * theme.scale))
                    .text_color(theme.muted_foreground)
                    .whitespace_nowrap()
                    .child(level.dir_label()),
            );

        bar = bar.child(
            div()
                .flex()
                .flex_none()
                .h(px(26.))
                .items_center()
                .rounded_full()
                .border_1()
                .border_color(theme.border)
                .bg(theme.card)
                .overflow_hidden()
                .child(field_part)
                .child(dir_part),
        );
    }

    // "+ Add level" dashed pill when < 4 levels
    if sort_levels.len() < 4 {
        let state_add_lv = state.clone();
        let levels_for_menu = sort_levels.clone();
        bar = bar.child(pressable(
            div()
                .id("sortbar-add-level")
                .flex()
                .flex_none()
                .h(px(26.))
                .items_center()
                .gap(px(5.))
                .rounded_full()
                .border_1()
                .border_dashed()
                .border_color(theme.border)
                .px(px(8.))
                .cursor_pointer()
                .on_click(move |ev: &ClickEvent, _w: &mut Window, cx: &mut App| {
                    let items = add_sort_level_menu(&levels_for_menu);
                    state_add_lv.update(cx, |st, cx| {
                        st.open_popup_menu(ev.position(), 208., items, cx);
                    });
                })
                .child(icon("plus", 12., theme.muted_foreground))
                .child(
                    div()
                        .text_size(px(12. * theme.scale))
                        .text_color(theme.muted_foreground)
                        .whitespace_nowrap()
                        .child("Add level"),
                ),
            theme,
            hover_accent,
            false,
        ));
    }

    // Spacer
    bar = bar.child(div().flex_1());

    // Item / selection count
    let count_text: SharedString = if selected_count > 1 {
        format!("{} selected", format_number(selected_count as i64)).into()
    } else {
        format!(
            "{} {}",
            format_number(total),
            if total == 1 { "item" } else { "items" }
        )
        .into()
    };

    bar = bar.child(
        div()
            .flex_none()
            .text_size(px(12. * theme.scale))
            .text_color(theme.muted_foreground)
            .whitespace_nowrap()
            .child(count_text),
    );

    // Customise ghost button (Cards view)
    if is_cards {
        let state_cust = state.clone();
        bar = bar.child(pressable(
            div()
                .id("sortbar-customise-btn")
                .flex()
                .flex_none()
                .h(px(24.))
                .items_center()
                .gap(px(6.))
                .rounded(px(6.))
                .px(px(8.))
                .cursor_pointer()
                .on_click(move |_: &ClickEvent, _w: &mut Window, cx: &mut App| {
                    state_cust.update(cx, |st, cx| {
                        st.open_dialog = Some(ActiveDialog::CustomizeCards);
                        cx.notify();
                    });
                })
                .child(icon("settings-2", 14., theme.muted_foreground))
                .child(
                    div()
                        .text_size(px(12. * theme.scale))
                        .text_color(theme.muted_foreground)
                        .whitespace_nowrap()
                        .child("Customise"),
                ),
            theme,
            hover_wash,
            false,
        ));
    }

    bar
}

/// Quiet Paper banner shown above the item list when viewing Duplicate Items.
pub fn render_duplicates_banner(
    state: &Entity<AppState>,
    theme: &ThemeTokens,
    cx: &Context<ItemsPaneView>,
) -> Option<gpui::AnyElement> {
    let st = state.read(cx);
    if st.view != LibraryView::Duplicates {
        return None;
    }

    let set_count = st
        .duplicate_groups
        .len()
        .max(st.duplicate_count.max(0) as usize);

    let title_text = match set_count {
        0 => "No duplicate sets found".to_owned(),
        1 => "1 duplicate set found".to_owned(),
        n => format!("{} duplicate sets found", format_number(n as i64)),
    };

    let hint_text = if set_count == 0 {
        "Your library currently has no matching duplicate records."
    } else {
        "Choose a master item to keep and merge attachments, notes, and tags into one record."
    };

    let state_merge = state.clone();
    let primary_hover = with_alpha(theme.primary, 0.90);

    let banner = div()
        .id("duplicates-merge-banner")
        .flex()
        .flex_none()
        .w_full()
        .items_center()
        .justify_between()
        .gap(px(12.))
        .border_b_1().border_color(with_alpha(theme.foreground, 0.22))
        .bg(mix_hsla(theme.foreground, 0.06, theme.card))
        .px(px(20.))
        .py(px(10.))
        .child(
            div()
                .flex()
                .flex_1()
                .min_w_0()
                .items_center()
                .gap(px(10.))
                .child(
                    div()
                        .flex()
                        .flex_none()
                        .size(px(28.))
                        .items_center()
                        .justify_center()
                        .rounded_full()
                        .bg(with_alpha(theme.primary, 0.12))
                        .child(icon("git-merge", 15., theme.primary)),
                )
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .flex_1()
                        .min_w_0()
                        .gap(px(2.))
                        .child(
                            div()
                                .text_size(px(13. * theme.scale))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(theme.foreground)
                                .truncate()
                                .child(title_text),
                        )
                        .child(
                            div()
                                .text_size(px(12. * theme.scale))
                                .text_color(theme.muted_foreground)
                                .truncate()
                                .child(hint_text),
                        ),
                ),
        )
        .child(pressable(
            div()
                .id("duplicates-merge-btn")
                .flex()
                .flex_none()
                .h(px(30.))
                .items_center()
                .gap(px(6.))
                .rounded(px(7.))
                .bg(theme.primary)
                .px(px(12.))
                .shadow(theme.primary_shadow())
                .cursor_pointer()
                .on_click(move |_: &ClickEvent, _w: &mut Window, cx: &mut App| {
                    state_merge.update(cx, |st, cx| {
                        st.run_menu_action(MenuAction::OpenDuplicateMerge, cx);
                    });
                })
                .child(icon("git-merge", 13., theme.primary_foreground))
                .child(
                    div()
                        .text_size(px(12.5 * theme.scale))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(theme.primary_foreground)
                        .whitespace_nowrap()
                        .child("Merge duplicates…"),
                ),
            theme,
            primary_hover,
            false,
        ));

    Some(banner.into_any_element())
}
