use gpui::{
    App, ClickEvent, Context, Div, Entity, FontWeight, Hsla, InteractiveElement, IntoElement,
    ParentElement, Role, SharedString, StatefulInteractiveElement, Styled, Toggled, Window, div,
    px,
};
use zn_i18n::MsgId;
use zn_ui_state::backend::saved_search_full;
use zn_ui_state::{
    AppState, GroupBy, LibraryView, MenuAction, QuickSearchMode, ViewMode,
};
use zn_ui_theme::{
    LogicalStyled, ThemeTokens, WhenExt, auto_bidi, focus_ring_shadows, icon,
    is_rtl, list_checkbox, mix_hsla, parse_hex_color, pressable, spinner, tr, v_divider,
    with_alpha,
};

use crate::ItemsPaneView;
use crate::cards::tag_tooltip;
use crate::menus::{
    add_menu, add_sort_level_menu, group_by_menu, localized_group_label,
    localized_qmode_label, quick_search_mode_menu, sort_level_menu, toolbar_overflow_menu,
    tools_menu,
};

/// Responsive layout tier for the item list search toolbar.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ToolbarMode {
    /// Wide desktop (`>= 660px` effective): full search mode label, labeled List/Classic toggle,
    /// Tools icon, and labeled Add button.
    Full,
    /// Medium (`500..660px`): short search mode label, icon-only List/Classic toggle, Tools icon,
    /// and labeled Add button.
    Compact,
    /// Narrow / mobile (`340..500px`): icon-only mode trigger, single view-mode switch icon,
    /// Tools icon, and icon-only Add button.
    Narrow,
    /// Ultra-narrow (`< 340px`, e.g. narrow split pane): icon-only mode trigger, combined overflow
    /// menu (View + Tools), and icon-only Add button.
    UltraNarrow,
}

/// Responsive layout tier for the Group / Sort bar below the toolbar.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SortBarMode {
    /// Wide (`>= 700px` effective): full `"Group"` / `"Sort"` / `"Add level"` labels.
    Full,
    /// Medium (`500..700px`): icon-only Group/Sort indicators, compact `"Level"`.
    Compact,
    /// Narrow / mobile (`< 500px`): icon-only Group/Sort indicators, `"+"` add-level pill, and
    /// icon-only Customise button with wrapping.
    Narrow,
}

/// Pick the toolbar collapse tier for a pane width at the given UI scale.
pub fn toolbar_mode_for_width(pane_width: f32, scale: f32) -> ToolbarMode {
    if !pane_width.is_finite() || pane_width <= 0.0 {
        return ToolbarMode::Full;
    }
    let eff = pane_width / scale.max(0.75);
    if eff >= 660.0 {
        ToolbarMode::Full
    } else if eff >= 500.0 {
        ToolbarMode::Compact
    } else if eff >= 340.0 {
        ToolbarMode::Narrow
    } else {
        ToolbarMode::UltraNarrow
    }
}

/// Pick the Group / Sort bar collapse tier for a pane width at the given UI scale.
pub fn sort_bar_mode_for_width(pane_width: f32, scale: f32) -> SortBarMode {
    if !pane_width.is_finite() || pane_width <= 0.0 {
        return SortBarMode::Full;
    }
    let eff = pane_width / scale.max(0.75);
    if eff >= 700.0 {
        SortBarMode::Full
    } else if eff >= 500.0 {
        SortBarMode::Compact
    } else {
        SortBarMode::Narrow
    }
}

pub(crate) fn is_narrow_toolbar_mode(mode: ToolbarMode) -> bool {
    matches!(mode, ToolbarMode::Narrow | ToolbarMode::UltraNarrow)
}

pub(crate) fn search_placeholder_for_mode(mode: QuickSearchMode, narrow: bool, on_new_tab: bool) -> SharedString {
    match (mode, narrow) {
        (QuickSearchMode::Fulltext, true) => tr(MsgId::ListSearchPlaceholderFulltextShort),
        (QuickSearchMode::Fulltext, false) => tr(MsgId::ListSearchPlaceholderFulltext),
        (QuickSearchMode::Semantic, true) => tr(MsgId::ListSearchPlaceholderSemanticShort),
        (QuickSearchMode::Semantic, false) => tr(MsgId::ListSearchPlaceholderSemantic),
        (_, true) => tr(MsgId::ToolbarSearchEllipsis),
        (_, false) if on_new_tab => tr(MsgId::NewTabSearchPlaceholder),
        (_, false) => tr(MsgId::ToolbarSearchPlaceholder),
    }
}

fn compact_qmode_label(mode: QuickSearchMode) -> SharedString {
    match mode {
        QuickSearchMode::TitleCreatorYear => tr(MsgId::ListCompactTitle),
        QuickSearchMode::Fields => tr(MsgId::ListCompactFields),
        QuickSearchMode::Everything => tr(MsgId::ListCompactAll),
        QuickSearchMode::Fulltext => tr(MsgId::ListCompactFulltext),
        QuickSearchMode::Semantic => tr(MsgId::ListCompactSemantic),
    }
}

fn effective_pane_width(this: &ItemsPaneView, window: &Window) -> f32 {
    let tb = this.toolbar_width.get();
    if tb > 0.0 {
        return tb;
    }
    let card = this.card_pane_width.get();
    if card > 0.0 {
        return card;
    }
    f32::from(window.viewport_size().width)
}

pub fn render_toolbar(
    this: &ItemsPaneView,
    theme: &ThemeTokens,
    window: &Window,
    cx: &Context<ItemsPaneView>,
) -> Div {
    let state = &this.state;
    let search_input = &this.search_input;
    let st = state.read(cx);
    let qmode = st.qmode;
    let has_query = !st.filter_query.is_empty();
    let has_adv_search = st.active_advanced_search.is_some();
    let search_slow = st.search_is_slow();
    let view_mode = this.view_mode(cx);

    let pane_width = effective_pane_width(this, window);
    let mode = toolbar_mode_for_width(pane_width, theme.scale);
    let narrow_bar = matches!(mode, ToolbarMode::Narrow | ToolbarMode::UltraNarrow);

    let hover_wash = with_alpha(theme.foreground, 0.05);
    let primary_hover = with_alpha(theme.primary, 0.90);

    // QuickSearchMode inline trigger
    let state_qm = state.clone();
    let qm_ring = focus_ring_shadows(theme);
    let qmode_lbl = localized_qmode_label(qmode);
    let mut qmode_btn = div()
        .id("toolbar-qmode-btn")
        .debug_selector(|| "toolbar-qmode-btn".into())
        .tab_index(0)
        .role(Role::Button)
        .aria_label(zn_ui_theme::tf(
            MsgId::ListSearchModeAria,
            &[("mode", zn_i18n::Arg::Text(&qmode_lbl))],
        ))
        .flex_row_dir(theme.dir)
        .flex_none()
        .h(px(30.))
        .ms(theme.dir, px(3.))
        .ps(theme.dir, px(if narrow_bar { 6. } else { 10. }))
        .pe(theme.dir, px(if narrow_bar { 4. } else { 6. }))
        .items_center()
        .gap(px(if narrow_bar { 2. } else { 4. }))
        .rounded(px(theme.radius_md))
        .cursor_pointer()
        .on_click(move |ev: &ClickEvent, _w: &mut Window, cx: &mut App| {
            state_qm.update(cx, |st, cx| {
                let items = quick_search_mode_menu(st);
                st.open_popup_menu(ev.position(), 236., items, cx);
            });
        });

    if has_adv_search {
        qmode_btn = qmode_btn.child(
            div()
                .flex_none()
                .size(px(6.))
                .rounded_full()
                .bg(theme.primary),
        );
    }

    match mode {
        ToolbarMode::Full => {
            qmode_btn = qmode_btn
                .when(qmode == QuickSearchMode::Semantic, |d| {
                    d.child(icon("sparkles", 12., theme.primary))
                })
                .child(
                    div()
                        .text_size(px(12. * theme.scale))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(if qmode == QuickSearchMode::Semantic {
                            theme.primary_deep
                        } else {
                            theme.muted_foreground
                        })
                        .whitespace_nowrap()
                        .child(qmode_lbl.clone()),
                );
        }
        ToolbarMode::Compact => {
            qmode_btn = qmode_btn
                .tooltip(tag_tooltip(zn_ui_theme::tf(
                    MsgId::ListSearchInTooltip,
                    &[("mode", zn_i18n::Arg::Text(&qmode_lbl))],
                )))
                .when(qmode == QuickSearchMode::Semantic, |d| {
                    d.child(icon("sparkles", 12., theme.primary))
                })
                .child(
                    div()
                        .text_size(px(12. * theme.scale))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(if qmode == QuickSearchMode::Semantic {
                            theme.primary_deep
                        } else {
                            theme.muted_foreground
                        })
                        .whitespace_nowrap()
                        .child(compact_qmode_label(qmode)),
                );
        }
        ToolbarMode::Narrow | ToolbarMode::UltraNarrow => {
            qmode_btn = qmode_btn
                .tooltip(tag_tooltip(zn_ui_theme::tf(
                    MsgId::ListSearchInTooltip,
                    &[("mode", zn_i18n::Arg::Text(&qmode_lbl))],
                )))
                .child(icon("sliders-horizontal", 13., theme.muted_foreground));
        }
    }
    qmode_btn = qmode_btn.child(icon("chevron-down", 12., theme.muted_foreground));
    let qmode_btn = pressable(qmode_btn, theme, hover_wash, false)
        .focus_visible(move |s| s.shadow(qm_ring));

    let search_min_w = match mode {
        ToolbarMode::Full => 170.,
        ToolbarMode::Compact => 130.,
        ToolbarMode::Narrow => 90.,
        ToolbarMode::UltraNarrow => 60.,
    };

    // SearchBox
    let mut search_box = div()
        .id("toolbar-search-box")
        .debug_selector(|| "toolbar-search-box".into())
        .flex_row_dir(theme.dir)
        .flex_1()
        .min_w(px(search_min_w))
        .h(px(36.))
        .rounded(px(theme.radius_md))
        .bg(theme.muted)
        .items_center()
        .overflow_hidden()
        .child(qmode_btn)
        .child(
            v_divider(18., theme)
                .ms(theme.dir, px(if narrow_bar { 3. } else { 6. }))
                .me(theme.dir, px(if narrow_bar { 6. } else { 10. })),
        )
        .child({
            let input_focus = search_input.clone();
            div()
                .flex_row_dir(theme.dir)
                .flex_1()
                .min_w_0()
                .h_full()
                .items_center()
                .cursor_text()
                .on_mouse_down(gpui::MouseButton::Left, move |_, window, cx| {
                    let fh = gpui::Focusable::focus_handle(input_focus.read(cx), cx);
                    window.focus(&fh, cx);
                })
                .when(mode != ToolbarMode::UltraNarrow, |d| {
                    d.child(icon("search", 15., theme.muted_foreground))
                })
                .child(
                    div()
                        .flex()
                        .flex_1()
                        .min_w_0()
                        .h_full()
                        .items_center()
                        .ps(theme.dir, px(if mode == ToolbarMode::UltraNarrow {
                            2.
                        } else if narrow_bar {
                            6.
                        } else {
                            8.
                        }))
                        .pe(theme.dir, px(if has_query {
                            4.
                        } else if narrow_bar {
                            8.
                        } else {
                            12.
                        }))
                        .child(search_input.clone()),
                )
        });

    if search_slow {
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
        let on_new_tab = this.new_tab.is_some();
        let state_clr = state.clone();
        let input_clr = search_input.clone();
        let clr_ring = focus_ring_shadows(theme);
        search_box = search_box.child(
            pressable(
                div()
                    .id("toolbar-search-clear")
                    .tab_index(0)
                    .role(Role::Button)
                    .aria_label(tr(MsgId::ListClearSearch))
                    .flex()
                    .flex_none()
                    .size(px(24.))
                    .mr(px(4.))
                    .items_center()
                    .justify_center()
                    .rounded(px(theme.radius_sm))
                    .cursor_pointer()
                    .on_click(move |_: &ClickEvent, window: &mut Window, cx: &mut App| {
                        input_clr.update(cx, |inp, cx| inp.set_text("", cx));
                        if on_new_tab {
                            window.focus(&gpui::Focusable::focus_handle(input_clr.read(cx), cx), cx);
                        }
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
            )
            .focus_visible(move |s| s.shadow(clr_ring)),
        );
    }

    // Primary Add button
    let state_add = state.clone();
    let add_labeled = matches!(mode, ToolbarMode::Full | ToolbarMode::Compact);
    let add_ring = focus_ring_shadows(theme);
    let mut add_btn = div()
        .id("toolbar-add-btn")
        .debug_selector(|| "toolbar-add-btn".into())
        .tab_index(0)
        .role(Role::Button)
        .aria_label(tr(MsgId::ToolbarAddItem))
        .flex_row_dir(theme.dir)
        .flex_none()
        .h(px(36.))
        .when(!add_labeled, |d| d.w(px(34.)).justify_center())
        .when(add_labeled, |d| {
            d.gap(px(6.))
                .px(px(if mode == ToolbarMode::Full { 14. } else { 11. }))
        })
        .items_center()
        .rounded(px(theme.radius_md))
        .bg(theme.primary)
        .shadow(theme.primary_shadow())
        .cursor_pointer()
        .on_click(move |ev: &ClickEvent, _w: &mut Window, cx: &mut App| {
            let items = add_menu();
            state_add.update(cx, |st, cx| {
                st.open_popup_menu(ev.position(), 244., items, cx);
            });
        })
        .child(icon("plus", 14., theme.primary_foreground));
    if add_labeled {
        add_btn = add_btn.child(
            div()
                .text_size(px(13. * theme.scale))
                .font_weight(FontWeight::MEDIUM)
                .text_color(theme.primary_foreground)
                .whitespace_nowrap()
                .child(tr(MsgId::CommonAdd)),
        );
    } else {
        add_btn = add_btn.tooltip(tag_tooltip(tr(MsgId::ToolbarAddItem)));
    }
    let add_btn = pressable(add_btn, theme, primary_hover, false)
        .focus_visible(move |s| s.shadow(add_ring));

    let (pad_x, gap_x) = match mode {
        ToolbarMode::Full => (16., 10.),
        ToolbarMode::Compact => (12., 8.),
        ToolbarMode::Narrow => (10., 6.),
        ToolbarMode::UltraNarrow => (8., 5.),
    };

    let mut row = div()
        .id("items-toolbar")
        .debug_selector(|| "items-toolbar".into())
        .role(Role::Toolbar)
        .aria_label(tr(MsgId::ListToolbarAria))
        .flex_row_dir(theme.dir)
        .flex_none()
        .w_full()
        .min_w_0()
        .overflow_hidden()
        .items_center()
        .border_b_1()
        .border_color(theme.border_soft)
        .px(px(pad_x))
        .pt(px(if narrow_bar { 10. } else { 14. }))
        .pb(px(if narrow_bar { 8. } else { 10. }))
        .gap(px(gap_x))
        .child(search_box);

    match mode {
        _ if this.new_tab.is_some() => {}
        ToolbarMode::Full | ToolbarMode::Compact => {
            let show_labels = mode == ToolbarMode::Full;
            let view_toggle = div()
                .id("toolbar-view-toggle")
                .debug_selector(|| "toolbar-view-toggle".into())
                .role(Role::RadioGroup)
                .aria_label(tr(MsgId::ListViewAria))
                .flex_row_dir(theme.dir)
                .flex_none()
                .items_center()
                .rounded(px(theme.radius_md))
                .bg(theme.muted)
                .p(px(3.))
                .child(view_pill(
                    "view-toggle-cards",
                    "layout-list",
                    tr(MsgId::ToolbarViewCards),
                    show_labels,
                    view_mode == ViewMode::Cards,
                    ViewMode::Cards,
                    state,
                    theme,
                ))
                .child(view_pill(
                    "view-toggle-table",
                    "table-2",
                    tr(MsgId::ToolbarViewTable),
                    show_labels,
                    view_mode == ViewMode::Table,
                    ViewMode::Table,
                    state,
                    theme,
                ));

            let state_tools = state.clone();
            let tools_ring = focus_ring_shadows(theme);
            let tools_btn = pressable(
                div()
                    .id("toolbar-tools-btn")
                    .debug_selector(|| "toolbar-tools-btn".into())
                    .tab_index(0)
                    .role(Role::Button)
                    .aria_label(tr(MsgId::A11yTools))
                    .flex()
                    .flex_none()
                    .size(px(32.))
                    .items_center()
                    .justify_center()
                    .rounded(px(theme.radius_md))
                    .cursor_pointer()
                    .tooltip(tag_tooltip(tr(MsgId::MenuTools)))
                    .on_click(move |ev: &ClickEvent, _w: &mut Window, cx: &mut App| {
                        state_tools.update(cx, |st, cx| {
                            let items = tools_menu(st);
                            st.open_popup_menu(ev.position(), 272., items, cx);
                        });
                    })
                    .child(icon("wrench", 16., theme.muted_foreground)),
                theme,
                hover_wash,
                false,
            )
            .focus_visible(move |s| s.shadow(tools_ring));

            row = row.child(view_toggle).child(tools_btn).child(add_btn);
        }
        ToolbarMode::Narrow => {
            // Single compact toggle button that flips between List and Classic table view.
            let state_vm = state.clone();
            let (vm_icon, vm_tip, next_mode) = match view_mode {
                ViewMode::Cards => ("table-2", tr(MsgId::ListSwitchToClassicTable), ViewMode::Table),
                ViewMode::Table => ("layout-list", tr(MsgId::ListSwitchToListView), ViewMode::Cards),
            };
            let vm_ring = focus_ring_shadows(theme);
            let view_switch_btn = pressable(
                div()
                    .id("toolbar-view-toggle-compact")
                    .debug_selector(|| "toolbar-view-toggle-compact".into())
                    .tab_index(0)
                    .role(Role::Button)
                    .aria_label(vm_tip.clone())
                    .flex()
                    .flex_none()
                    .size(px(32.))
                    .items_center()
                    .justify_center()
                    .rounded(px(theme.radius_md))
                    .bg(theme.muted)
                    .cursor_pointer()
                    .tooltip(tag_tooltip(vm_tip))
                    .on_click(move |_: &ClickEvent, _w: &mut Window, cx: &mut App| {
                        state_vm.update(cx, |st, cx| st.set_view_mode(next_mode, cx));
                    })
                    .child(icon(vm_icon, 15., theme.foreground)),
                theme,
                hover_wash,
                false,
            )
            .focus_visible(move |s| s.shadow(vm_ring));

            let state_tools = state.clone();
            let tools_ring = focus_ring_shadows(theme);
            let tools_btn = pressable(
                div()
                    .id("toolbar-tools-btn")
                    .debug_selector(|| "toolbar-tools-btn".into())
                    .tab_index(0)
                    .role(Role::Button)
                    .aria_label(tr(MsgId::ListTools))
                    .flex()
                    .flex_none()
                    .size(px(32.))
                    .items_center()
                    .justify_center()
                    .rounded(px(theme.radius_md))
                    .cursor_pointer()
                    .tooltip(tag_tooltip(tr(MsgId::ListTools)))
                    .on_click(move |ev: &ClickEvent, _w: &mut Window, cx: &mut App| {
                        state_tools.update(cx, |st, cx| {
                            let items = tools_menu(st);
                            st.open_popup_menu(ev.position(), 272., items, cx);
                        });
                    })
                    .child(icon("wrench", 16., theme.muted_foreground)),
                theme,
                hover_wash,
                false,
            )
            .focus_visible(move |s| s.shadow(tools_ring));

            row = row.child(view_switch_btn).child(tools_btn).child(add_btn);
        }
        ToolbarMode::UltraNarrow => {
            // Combine View switcher + Tools into a single overflow button so search stays usable.
            let state_more = state.clone();
            let more_ring = focus_ring_shadows(theme);
            let overflow_btn = pressable(
                div()
                    .id("toolbar-overflow-btn")
                    .debug_selector(|| "toolbar-overflow-btn".into())
                    .tab_index(0)
                    .role(Role::Button)
                    .aria_label(tr(MsgId::ListViewAndToolsAria))
                    .flex()
                    .flex_none()
                    .size(px(32.))
                    .items_center()
                    .justify_center()
                    .rounded(px(theme.radius_md))
                    .cursor_pointer()
                    .tooltip(tag_tooltip(tr(MsgId::ListViewAndTools)))
                    .on_click(move |ev: &ClickEvent, _w: &mut Window, cx: &mut App| {
                        state_more.update(cx, |st, cx| {
                            let items = toolbar_overflow_menu(st);
                            st.open_popup_menu(ev.position(), 260., items, cx);
                        });
                    })
                    .child(icon("ellipsis", 16., theme.muted_foreground)),
                theme,
                hover_wash,
                false,
            )
            .focus_visible(move |s| s.shadow(more_ring));

            row = row.child(overflow_btn).child(add_btn);
        }
    }

    let measured_width = this.toolbar_width.clone();
    let entity_for_width = cx.entity().clone();
    let search_for_width = this.search_input.clone();
    let state_for_width = this.state.clone();
    let (scale, on_new_tab) = (theme.scale, this.new_tab.is_some());

    div()
        .flex()
        .flex_col()
        .flex_none()
        .w_full()
        .min_w_0()
        .overflow_hidden()
        .on_children_prepainted(move |bounds, _window, cx| {
            if let Some(first) = bounds.first() {
                let width = f32::from(first.size.width);
                let prev = measured_width.get();
                let prev_mode = toolbar_mode_for_width(prev, scale);
                let next_mode = toolbar_mode_for_width(width, scale);
                let mode_changed = prev_mode != next_mode;
                let sort_changed = sort_bar_mode_for_width(prev, scale)
                    != sort_bar_mode_for_width(width, scale);
                if width > 0.0
                    && (prev <= 0.0
                        || mode_changed
                        || sort_changed
                        || (width - prev).abs() > crate::WIDTH_NOTIFY_THRESHOLD_PX)
                {
                    let prev_narrow = is_narrow_toolbar_mode(prev_mode);
                    let next_narrow = is_narrow_toolbar_mode(next_mode);
                    measured_width.set(width);
                    if prev_narrow != next_narrow {
                        let qmode = state_for_width.read(cx).qmode;
                        let ph = search_placeholder_for_mode(qmode, next_narrow, on_new_tab);
                        search_for_width.update(cx, |inp, cx| inp.set_placeholder(ph, cx));
                    }
                    crate::redraw_with_new_width(&entity_for_width, cx);
                }
            }
        })
        .child(row)
}

#[allow(clippy::too_many_arguments)]
fn view_pill(
    id: &'static str,
    icon_name: &'static str,
    label: SharedString,
    show_label: bool,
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

    let ring = focus_ring_shadows(theme);
    let mut pill = div()
        .id(id)
        .tab_index(0)
        .role(Role::RadioButton)
        .aria_label(label.clone())
        .aria_toggled(if active { Toggled::True } else { Toggled::False })
        .flex_row_dir(theme.dir)
        .flex_none()
        .h(px(30.))
        .items_center()
        .justify_center()
        .gap(px(6.))
        .rounded(px(theme.radius_sm))
        .px(px(if show_label { 10. } else { 8. }))
        .cursor_pointer()
        .when(active, |d| {
            d.bg(theme.background).shadow(theme.sm_shadow())
        })
        .on_click(move |_: &ClickEvent, _w: &mut Window, cx: &mut App| {
            state_c.update(cx, |st, cx| st.set_view_mode(target, cx));
        })
        .child(icon(icon_name, 14., fg));

    if show_label {
        pill = pill.child(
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
        );
    } else {
        pill = pill.tooltip(tag_tooltip(label));
    }

    pressable(pill, theme, hover_bg, false).focus_visible(move |s| s.shadow(ring))
}

pub fn render_sort_bar(
    this: &ItemsPaneView,
    theme: &ThemeTokens,
    window: &Window,
    cx: &Context<ItemsPaneView>,
) -> gpui::Stateful<Div> {
    let state = &this.state;
    let st = state.read(cx);
    let group_by = st.group_by;
    let sort_levels = st.sort_levels.clone();
    let loaded_count = st.items.len();
    let selected_count = st.selected_keys.len();
    let show_checkboxes = st.show_list_checkboxes;
    let is_cards = this.view_mode(cx) == ViewMode::Cards;
    let all_selected = is_cards && show_checkboxes && this.all_selected(st);
    let some_selected = is_cards && show_checkboxes && selected_count > 0 && !all_selected;

    let pane_width = effective_pane_width(this, window);
    let mode = sort_bar_mode_for_width(pane_width, theme.scale);
    let full = mode == SortBarMode::Full;
    let narrow = mode == SortBarMode::Narrow;

    let hover_accent = with_alpha(theme.accent, 0.60);
    let hover_wash = with_alpha(theme.foreground, 0.05);

    // GroupChip
    let group_none = group_by == GroupBy::None;
    let state_grp = state.clone();
    let group_chip = div()
        .id("sortbar-group-chip")
        .debug_selector(|| "sortbar-group-chip".into())
        .flex_row_dir(theme.dir)
        .flex_none()
        .h(px(26.))
        .items_center()
        .gap(px(4.))
        .rounded_full()
        .border_1()
        .px(px(if narrow { 8. } else { 10. }))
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
                .child(localized_group_label(group_by)),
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

    let gap_x = if full { 8. } else { 6. };
    let pad_x = if full { 20. } else { 12. };

    // Left controls (optional Select All in Cards view + Group + Sort + Level chips + Add level). Only these wrap: what
    // is at the end of the bar stays on the first line.
    let mut left_controls = div()
        .flex_row_dir(theme.dir)
        .flex_wrap()
        .flex_1()
        .min_w_0()
        .items_center()
        .gap_x(px(gap_x))
        .gap_y(px(4.));

    if is_cards && show_checkboxes && loaded_count > 0 {
        let state_sel_all = state.clone();
        let tip = if selected_count > 0 {
            tr(MsgId::ListDeselectAll)
        } else {
            tr(MsgId::ListSelectAll)
        };
        left_controls = left_controls.child(
            div()
                .id("sortbar-select-all")
                .debug_selector(|| "sortbar-select-all".into())
                .flex()
                .flex_none()
                .h(px(26.))
                .items_center()
                .gap(px(6.))
                .px(px(4.))
                .rounded(px(theme.radius_md))
                .cursor_pointer()
                .tooltip(tag_tooltip(tip))
                .hover(move |s| s.bg(hover_wash))
                .on_click(move |_: &ClickEvent, _w: &mut Window, cx: &mut App| {
                    state_sel_all.update(cx, |st, cx| st.toggle_select_all_items(cx));
                })
                .child(list_checkbox(
                    "sortbar-select-all-box",
                    all_selected,
                    some_selected,
                    theme,
                )),
        );
    }

    left_controls = left_controls
        // Group label / icon
        .child(
            div()
                .id("sortbar-group-label")
                .flex_row_dir(theme.dir)
                .flex_none()
                .items_center()
                .gap(px(6.))
                .when(!full, |d| d.tooltip(tag_tooltip(tr(MsgId::ToolbarGroupBy))))
                .child(icon("layout-panel-top", 14., theme.muted_foreground))
                .when(full, |d| {
                    d.child(
                        div()
                            .text_size(px(12. * theme.scale))
                            .text_color(theme.muted_foreground)
                            .whitespace_nowrap()
                            .child(tr(MsgId::ToolbarGroup)),
                    )
                }),
        )
        .child(group_chip)
        .child(v_divider(16., theme).mx(px(if full { 2. } else { 0. })))
        // Sort label / icon
        .child(
            div()
                .id("sortbar-sort-label")
                .flex_row_dir(theme.dir)
                .flex_none()
                .items_center()
                .gap(px(6.))
                .when(!full, |d| d.tooltip(tag_tooltip(tr(MsgId::ToolbarSortBy))))
                .child(icon("arrow-down-up", 14., theme.muted_foreground))
                .when(full, |d| {
                    d.child(
                        div()
                            .text_size(px(12. * theme.scale))
                            .text_color(theme.muted_foreground)
                            .whitespace_nowrap()
                            .child(tr(MsgId::ToolbarSort)),
                    )
                }),
        );

    let visible_levels: Vec<_> = sort_levels
        .iter()
        .enumerate()
        .filter(|(_, l)| st.has_sort_column(&l.key))
        .collect();
    let level_count = visible_levels.len();
    for (display_idx, &(idx, level)) in visible_levels.iter().enumerate() {
        if display_idx > 0 {
            left_controls = left_controls.child(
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
            .flex_row_dir(theme.dir)
            .h_full()
            .items_center()
            .gap(px(if narrow { 4. } else { 6. }))
            .ps(theme.dir, px(if narrow { 8. } else { 10. }))
            .pe(theme.dir, px(if narrow { 3. } else { 4. }))
            .child(
                div()
                    .text_size(px(12. * theme.scale))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(with_alpha(theme.foreground, 0.90))
                    .child(format!("{}", display_idx + 1)),
            )
            .child(
                div()
                    .text_size(px(12. * theme.scale))
                    .text_color(with_alpha(theme.foreground, 0.90))
                    .whitespace_nowrap()
                    .child(SharedString::from(st.sort_key_label(&key))),
            );

        if !locked {
            let state_lv = state.clone();
            let key_c = key.clone();
            field_part = field_part
                .cursor_pointer()
                .hover(move |s| s.bg(hover_accent))
                .on_click(move |ev: &ClickEvent, _w: &mut Window, cx: &mut App| {
                    state_lv.update(cx, |st, cx| {
                        let items = sort_level_menu(st, idx, &key_c, removable);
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
            .min_w(px(22.))
            .items_center()
            .justify_center()
            .pl(px(3.))
            .pr(px(if narrow { 7. } else { 10. }))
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
                    .child(st.sort_dir_label(level)),
            );

        left_controls = left_controls.child(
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
        let add_lv_label = match mode {
            SortBarMode::Full => Some(tr(MsgId::ListAddLevel)),
            SortBarMode::Compact => Some(tr(MsgId::ListLevelShort)),
            SortBarMode::Narrow => None,
        };
        let mut add_lv_btn = div()
            .id("sortbar-add-level")
            .debug_selector(|| "sortbar-add-level".into())
            .flex_row_dir(theme.dir)
            .flex_none()
            .h(px(26.))
            .when(add_lv_label.is_none(), |d| d.w(px(26.)).justify_center())
            .when(add_lv_label.is_some(), |d| d.gap(px(5.)).px(px(8.)))
            .items_center()
            .rounded_full()
            .border_1()
            .border_dashed()
            .border_color(theme.border)
            .cursor_pointer()
            .when(add_lv_label.is_none(), |d| {
                d.tooltip(tag_tooltip(tr(MsgId::ListAddSortLevelTooltip)))
            })
            .on_click(move |ev: &ClickEvent, _w: &mut Window, cx: &mut App| {
                state_add_lv.update(cx, |st, cx| {
                    let items = add_sort_level_menu(st, &levels_for_menu);
                    st.open_popup_menu(ev.position(), 208., items, cx);
                });
            })
            .child(icon("plus", 12., theme.muted_foreground));
        if let Some(lbl) = add_lv_label {
            add_lv_btn = add_lv_btn.child(
                div()
                    .text_size(px(12. * theme.scale))
                    .text_color(theme.muted_foreground)
                    .whitespace_nowrap()
                    .child(lbl),
            );
        }
        left_controls = left_controls.child(pressable(add_lv_btn, theme, hover_accent, false));
    }

    let state_cust = state.clone();
    let place = this.customise_button.clone();
    let customise_open = st.customise_open;
    let cust_btn = div()
        .id("sortbar-customise-btn")
        .debug_selector(|| "sortbar-customise-btn".into())
        .flex()
        .flex_none()
        .h(px(24.))
        .w(px(26.))
        .items_center()
        .justify_center()
        .rounded(px(theme.radius_md))
        .cursor_pointer()
        .when(!customise_open, |d| {
            d.tooltip(tag_tooltip(tr(if is_cards {
                MsgId::ListCustomiseCards
            } else {
                MsgId::MenuCustomiseClassic
            })))
        })
        .when(customise_open, |d| d.bg(hover_accent))
        .on_click(move |_, _w: &mut Window, cx: &mut App| {
            state_cust.update(cx, |st, cx| st.run_menu_action(MenuAction::ToggleCustomisePanel, cx));
        })
        .child(gpui::canvas(move |bounds, _, _| place.set(bounds), |_, _, _, _| {}).absolute().top_0().left_0().size_full())
        .child(icon("settings-2", 14., theme.muted_foreground));
    let right_controls = div().flex().flex_none().h(px(26.)).items_center();
    let right_controls = match &this.new_tab {
        Some(page) => {
            let count = crate::scrollbar::items_phrase(page.count(page.scope) as i64);
            right_controls
                .debug_selector({
                    let count = count.clone();
                    move || format!("new-tab-count: {count}")
                })
                .text_size(px(12. * theme.scale))
                .text_color(theme.muted_foreground)
                .whitespace_nowrap()
                .child(count)
        }
        None => right_controls.child(pressable(cust_btn, theme, hover_wash, false)),
    };
    let bar = this.sort_bar.clone();
    let panel = crate::customise::open_place(this, theme, window, cx)
        .map(|place| crate::customise::render(this, theme, place, window, cx));

    div()
        .id("items-sort-bar")
        .debug_selector(|| "items-sort-bar".into())
        .flex_row_dir(theme.dir)
        .flex_none()
        .w_full()
        .min_w_0()
        .items_start()
        .gap(px(8.))
        .border_b_1()
        .border_color(theme.border)
        .px(px(pad_x))
        .py(px(6.))
        .overflow_hidden()
        .relative()
        .child(gpui::canvas(move |bounds, _, _| bar.set(bounds), |_, _, _, _| {}).absolute().top_0().left_0().size_full())
        .child(left_controls)
        .child(right_controls)
        .children(panel)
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

    let title_text = if st.duplicates_loading {
        tr(MsgId::ListDupScanning)
    } else if set_count == 0 {
        tr(MsgId::ListDupNoneFound)
    } else {
        zn_ui_theme::tp(
            MsgId::ListDupSetsFound,
            set_count as i64,
            &[("count", zn_i18n::Arg::Int(set_count as i64))],
        )
    };

    let hint_text = if st.duplicates_loading {
        tr(MsgId::ListDupScanningDesc)
    } else if set_count == 0 {
        tr(MsgId::ListDupNoneDesc)
    } else {
        tr(MsgId::ListDupChooseDesc)
    };

    let state_merge = state.clone();
    let primary_hover = with_alpha(theme.primary, 0.90);

    let banner = div()
        .id("duplicates-merge-banner")
        .flex()
        .flex_wrap()
        .flex_none()
        .w_full()
        .min_w_0()
        .items_center()
        .justify_between()
        .gap_x(px(12.))
        .gap_y(px(8.))
        .border_b_1().border_color(with_alpha(theme.foreground, 0.22))
        .bg(mix_hsla(theme.foreground, 0.06, theme.card))
        .px(px(16.))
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
                .rounded(px(theme.radius_md))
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
                        .child(tr(MsgId::ListMergeDuplicates)),
                ),
            theme,
            primary_hover,
            false,
        ));

    Some(banner.into_any_element())
}

/// Maximum width of a single chip in the tag filter bar (px).
pub const TAG_FILTER_CHIP_MAX_W: f32 = 180.0;
/// Horizontal padding on each side of the tag filter bar (px).
pub const TAG_FILTER_BAR_PX: f32 = 16.0;
/// Horizontal gap between items in the tag filter bar (px).
pub const TAG_FILTER_GAP_X: f32 = 6.0;
/// Maximum number of wrapped lines shown by the tag filter bar before collapsing into `+N more`.
pub const TAG_FILTER_MAX_LINES: usize = 2;

/// How many active-tag chips the tag filter bar draws directly (up to two lines), how many
/// collapse into `+N more`, and the maximum width each chip may take so it never widens the list.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TagFilterBarFit {
    pub shown: usize,
    pub hidden: usize,
    pub chip_max_w: f32,
}

/// Conservative estimated text width (px) for a label in the tag filter bar.
/// Slightly overestimating ensures greedy two-line wrapping never spills onto a third line.
fn estimated_label_width(text: &str, font_size: f32) -> f32 {
    let units: f32 = text
        .chars()
        .map(|ch| if ch.is_ascii() { 0.62 } else { 1.05 })
        .sum();
    (units * font_size + 4.0).ceil()
}

/// Inner width available for chips and controls inside the tag filter bar at a given pane width.
pub fn tag_filter_bar_inner_width(pane_width: f32) -> f32 {
    (pane_width - TAG_FILTER_BAR_PX * 2.0).max(0.0)
}

/// Estimated width of the leading `[tag icon] Tagged` label.
pub fn tag_filter_leading_width(scale: f32) -> f32 {
    let font_size = 12.0 * scale;
    13.0 + 5.0 + estimated_label_width(zn_ui_theme::tr(zn_i18n::MsgId::ListTagged).as_ref(), font_size)
}

/// Estimated width of the trailing `Clear` button.
pub fn tag_filter_clear_width(scale: f32) -> f32 {
    let font_size = 11.5 * scale;
    14.0 + estimated_label_width(zn_ui_theme::tr(zn_i18n::MsgId::ListClear).as_ref(), font_size)
}

/// Estimated width of the `+N more` collapse chip.
pub fn tag_filter_more_width(hidden: usize, scale: f32) -> f32 {
    let font_size = 11.5 * scale;
    let label = zn_ui_theme::tf(
        zn_i18n::MsgId::ListToolbarPlusMore,
        &[("count", zn_i18n::Arg::Int(hidden as i64))],
    );
    18.0 + estimated_label_width(label.as_ref(), font_size)
}

/// Horizontal chrome (border, padding, optional colour dot, remove button, gaps) inside a tag
/// filter chip, excluding the tag text itself.
pub fn tag_filter_chip_chrome_width(has_color_dot: bool) -> f32 {
    if has_color_dot { 44.0 } else { 34.0 }
}

/// Estimated width of a tag filter chip, capped at `chip_max_w`.
pub fn tag_filter_chip_width(tag: &str, has_color_dot: bool, scale: f32, chip_max_w: f32) -> f32 {
    let font_size = 11.5 * scale;
    let chrome = tag_filter_chip_chrome_width(has_color_dot);
    (chrome + estimated_label_width(tag, font_size))
        .ceil()
        .min(chip_max_w)
}

fn wrapped_lines(items: impl IntoIterator<Item = f32>, available_width: f32, gap: f32) -> usize {
    let mut lines = 1usize;
    let mut line_w = 0.0_f32;
    let mut first = true;
    for w in items {
        if first {
            line_w = w;
            first = false;
        } else if line_w + gap + w <= available_width {
            line_w += gap + w;
        } else {
            lines += 1;
            line_w = w;
        }
    }
    lines
}

/// Compute how many chips fit within `TAG_FILTER_MAX_LINES` (2) lines at `pane_width`, along with
/// the leading `"Tagged"` label, optional `"+N more"` chip, and trailing `"Clear"` button.
///
/// When `pane_width <= 0.0` (first frame before prepaint measures the pane), every chip is shown
/// at the default `TAG_FILTER_CHIP_MAX_W` cap and the bar re-renders once measured.
pub fn fit_tag_filter_bar(
    tags: &[(&str, bool)],
    pane_width: f32,
    scale: f32,
) -> TagFilterBarFit {
    let total = tags.len();
    if total == 0 {
        return TagFilterBarFit {
            shown: 0,
            hidden: 0,
            chip_max_w: TAG_FILTER_CHIP_MAX_W,
        };
    }

    let available = tag_filter_bar_inner_width(pane_width);
    if !(available > 0.0) || !available.is_finite() {
        return TagFilterBarFit {
            shown: total,
            hidden: 0,
            chip_max_w: TAG_FILTER_CHIP_MAX_W,
        };
    }

    let label_w = tag_filter_leading_width(scale);
    let clear_w = tag_filter_clear_width(scale);
    let chip_max_w = TAG_FILTER_CHIP_MAX_W
        .min((available - clear_w - TAG_FILTER_GAP_X).max(60.0))
        .min(available);

    let chip_widths: Vec<f32> = tags
        .iter()
        .map(|(name, has_dot)| tag_filter_chip_width(name, *has_dot, scale, chip_max_w))
        .collect();

    for shown in (0..=total).rev() {
        let hidden = total - shown;
        let more_w = (hidden > 0).then(|| tag_filter_more_width(hidden, scale));
        let lines = wrapped_lines(
            std::iter::once(label_w)
                .chain(chip_widths[..shown].iter().copied())
                .chain(more_w)
                .chain(std::iter::once(clear_w)),
            available,
            TAG_FILTER_GAP_X,
        );
        if lines <= TAG_FILTER_MAX_LINES {
            return TagFilterBarFit {
                shown,
                hidden,
                chip_max_w,
            };
        }
    }

    if total == 1 {
        TagFilterBarFit {
            shown: 1,
            hidden: 0,
            chip_max_w,
        }
    } else {
        TagFilterBarFit {
            shown: 0,
            hidden: total,
            chip_max_w,
        }
    }
}

/// Active tag filter bar shown directly under the item list toolbar while `tag_filter` is
/// non-empty. Reads like a sentence ("Tagged [chip] [chip] Clear"), wraps up to two lines,
/// truncates long tag names with an ellipsis, and collapses overflow into a `"+N more"` chip
/// that opens the sidebar Tags pane without clearing any selected tags.
pub fn render_tag_filter_bar(
    this: &ItemsPaneView,
    theme: &ThemeTokens,
    cx: &Context<ItemsPaneView>,
) -> Option<gpui::AnyElement> {
    let (active_tags, tag_colors) = {
        let st = this.state.read(cx);
        if st.tag_filter.is_empty() {
            return None;
        }
        (st.tag_filter.clone(), st.tag_colors.clone())
    };

    let measured = this.tag_bar_width.get();
    let pane_width = if measured > 0.0 {
        measured
    } else {
        this.card_pane_width.get()
    };

    let tag_entries: Vec<(&str, Option<Hsla>)> = active_tags
        .iter()
        .map(|name| {
            let color = tag_colors
                .get(name)
                .and_then(|c| parse_hex_color(&c.color));
            (name.as_str(), color)
        })
        .collect();
    let fit_inputs: Vec<(&str, bool)> = tag_entries
        .iter()
        .map(|(name, color)| (*name, color.is_some()))
        .collect();
    let mut fit = fit_tag_filter_bar(&fit_inputs, pane_width, theme.scale);
    // The chip for the rest opens the tags of the sidebar, which a New Tab page does not have.
    if this.new_tab.is_some() {
        (fit.shown, fit.hidden) = (fit_inputs.len(), 0);
    }

    let chip_h = (22.0 * theme.scale).round().max(22.0);
    let label_font = 12.0 * theme.scale;
    let chip_font = 11.5 * theme.scale;
    let chip_hover_bg = with_alpha(theme.primary, 0.20);
    let remove_hover_bg = with_alpha(theme.primary, 0.22);
    let clear_hover_bg = with_alpha(theme.foreground, 0.06);
    let clear_hover_fg = theme.foreground;

    let mut row = div()
        .id("tag-filter-bar")
        .debug_selector(|| "tag-filter-bar".into())
        .flex()
        .flex_wrap()
        .w_full()
        .min_w_0()
        .items_center()
        .gap_x(px(TAG_FILTER_GAP_X))
        .gap_y(px(4.))
        .px(px(TAG_FILTER_BAR_PX))
        .py(px(6.))
        .border_b_1()
        .border_color(theme.border_soft)
        .bg(theme.header_tint)
        .overflow_hidden()
        .child(
            div()
                .flex()
                .flex_none()
                .h(px(chip_h))
                .items_center()
                .gap(px(5.))
                .child(icon("tag", 13., theme.muted_foreground))
                .child(
                    div()
                        .text_size(px(label_font))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(theme.muted_foreground)
                        .whitespace_nowrap()
                        .child(tr(MsgId::ListTagged)),
                ),
        );

    for (idx, (tag_name, dot_color)) in tag_entries.iter().take(fit.shown).enumerate() {
        let tag_for_chip = (*tag_name).to_owned();
        let tag_for_remove = (*tag_name).to_owned();
        let tag_for_tip = (*tag_name).to_owned();
        let state_chip = this.state.clone();
        let state_remove = this.state.clone();
        let chrome = tag_filter_chip_chrome_width(dot_color.is_some());
        let label_max_w = (fit.chip_max_w - chrome).max(20.0);

        let mut chip = div()
            .id(SharedString::from(format!("tag-filter-chip-{idx}")))
            .debug_selector(move || format!("tag-filter-chip-{idx}"))
            .flex()
            .flex_none()
            .h(px(chip_h))
            .max_w(px(fit.chip_max_w))
            .items_center()
            .gap(px(4.))
            .rounded_full()
            .border_1()
            .border_color(theme.primary_line)
            .bg(theme.primary_tint)
            .pl(px(8.))
            .pr(px(4.))
            .cursor_pointer()
            .hover(move |s| s.bg(chip_hover_bg))
            .tooltip(crate::cards::tag_tooltip(tag_for_tip))
            .on_click(move |_: &ClickEvent, _w: &mut Window, cx: &mut App| {
                let t = tag_for_chip.clone();
                state_chip.update(cx, |st, cx| {
                    st.remove_tag_filter(&t, cx);
                });
            });

        if let Some(c) = dot_color {
            chip = chip.child(div().size(px(6.)).flex_none().rounded_full().bg(*c));
        }

        let remove_btn = div()
            .id(SharedString::from(format!("tag-filter-chip-remove-{idx}")))
            .debug_selector(move || format!("tag-filter-chip-remove-{idx}"))
            .flex()
            .flex_none()
            .size(px(16.))
            .items_center()
            .justify_center()
            .rounded_full()
            .cursor_pointer()
            .hover(move |s| s.bg(remove_hover_bg))
            .on_click(move |_: &ClickEvent, _w: &mut Window, cx: &mut App| {
                cx.stop_propagation();
                let t = tag_for_remove.clone();
                state_remove.update(cx, |st, cx| {
                    st.remove_tag_filter(&t, cx);
                });
            })
            .child(icon("x", 10., theme.primary_deep));

        chip = chip
            .child(
                div()
                    .min_w_0()
                    .max_w(px(label_max_w))
                    .overflow_hidden()
                    .whitespace_nowrap()
                    .text_ellipsis()
                    .text_size(px(chip_font))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(theme.primary_deep)
                    .when(is_rtl(tag_name), |d| d.text_right())
                    .child(auto_bidi(tag_name)),
            )
            .child(remove_btn);

        row = row.child(chip);
    }

    if fit.hidden > 0 {
        let state_more = this.state.clone();
        let hidden_names: Vec<&str> = tag_entries[fit.shown..]
            .iter()
            .map(|(name, _)| *name)
            .collect();
        let joined = hidden_names.join(", ");
        let more_tip = zn_ui_theme::tf(
            MsgId::ListShowInTagsPane,
            &[("tags", zn_i18n::Arg::Text(&joined))],
        );
        let more_hover_bg = with_alpha(theme.primary, 0.14);
        row = row.child(
            div()
                .id("tag-filter-more")
                .debug_selector(|| "tag-filter-more".into())
                .flex()
                .flex_none()
                .h(px(chip_h))
                .items_center()
                .rounded_full()
                .border_1()
                .border_color(theme.primary_line)
                .bg(theme.primary_soft)
                .px(px(8.))
                .cursor_pointer()
                .hover(move |s| s.bg(more_hover_bg))
                .tooltip(crate::cards::tag_tooltip(more_tip))
                .on_click(move |_: &ClickEvent, _w: &mut Window, cx: &mut App| {
                    state_more.update(cx, |st, cx| {
                        st.left_open = true;
                        st.set_tags_section_open(true, cx);
                    });
                })
                .child(
                    div()
                        .text_size(px(chip_font))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(theme.primary_deep)
                        .whitespace_nowrap()
                        .child(zn_ui_theme::tf(
                            MsgId::ListPlusMore,
                            &[("count", zn_i18n::Arg::Int(fit.hidden as i64))],
                        )),
                ),
        );
    }

    let state_clear = this.state.clone();
    row = row.child(
        div()
            .id("tag-filter-clear")
            .debug_selector(|| "tag-filter-clear".into())
            .flex()
            .flex_none()
            .h(px(chip_h))
            .items_center()
            .rounded_full()
            .px(px(7.))
            .cursor_pointer()
            .text_color(theme.muted_foreground)
            .hover(move |s| s.bg(clear_hover_bg).text_color(clear_hover_fg))
            .on_click(move |_: &ClickEvent, _w: &mut Window, cx: &mut App| {
                state_clear.update(cx, |st, cx| {
                    st.run_menu_action(MenuAction::ClearTagFilter, cx);
                });
            })
            .child(
                div()
                    .text_size(px(chip_font))
                    .font_weight(FontWeight::MEDIUM)
                    .whitespace_nowrap()
                    .child(zn_ui_theme::tr(zn_i18n::MsgId::CommonClear)),
            ),
    );

    let measured_width = this.tag_bar_width.clone();
    let entity_for_width = cx.entity().clone();
    let wrapper = div()
        .flex()
        .flex_col()
        .flex_none()
        .w_full()
        .min_w_0()
        .overflow_hidden()
        .on_children_prepainted(move |bounds, _window, cx| {
            if let Some(first) = bounds.first() {
                let width = f32::from(first.size.width);
                let prev = measured_width.get();
                if width > 0.0
                    && (prev <= 0.0 || (width - prev).abs() > crate::WIDTH_NOTIFY_THRESHOLD_PX)
                {
                    measured_width.set(width);
                    crate::redraw_with_new_width(&entity_for_width, cx);
                }
            }
        })
        .child(row);

    Some(wrapper.into_any_element())
}

const STORAGE_SETTINGS_URL: &str = "https://www.zotero.org/settings/storage";

/// Classification for a borrowed slice emitted by [`scan_quick_tokens`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum QuickTokenKind {
    /// Structured field shorthand including its trailing colon (e.g. `by:`, `tag:`)
    /// or natural-language field name preceding `is` / `contains`.
    FieldKey,
    /// Natural-language comparison operator (`is`, `contains`).
    Operator,
    /// Boolean operator (`and`, `or`, `not`, `&&`, `||`, or `-` before a field shorthand).
    BooleanOp,
    /// Grouping parenthesis (`(` or `)`).
    Paren,
    /// Double- or single-quoted literal value (including quote delimiters).
    QuotedValue,
    /// Value attached to a field shorthand or operator (e.g. `smith`, `2020`, `10.1000/foo:bar`).
    Value,
    /// Unstructured plain-text token (including literal DOIs like `10.1000/foo:bar` and URLs).
    Plain,
}

/// Zero-allocation syntax token borrowing directly from the search input string.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct QuickToken<'a> {
    pub kind: QuickTokenKind,
    pub text: &'a str,
}

#[inline]
fn is_structured_field_key(raw: &str) -> bool {
    raw.eq_ignore_ascii_case("by")
        || raw.eq_ignore_ascii_case("author")
        || raw.eq_ignore_ascii_case("creator")
        || raw.eq_ignore_ascii_case("after")
        || raw.eq_ignore_ascii_case("before")
        || raw.eq_ignore_ascii_case("year")
        || raw.eq_ignore_ascii_case("tag")
        || raw.eq_ignore_ascii_case("title")
        || raw.eq_ignore_ascii_case("type")
        || raw.eq_ignore_ascii_case("doi")
        || raw.eq_ignore_ascii_case("venue")
        || raw.eq_ignore_ascii_case("journal")
        || raw.eq_ignore_ascii_case("publication")
        || raw.eq_ignore_ascii_case("collection")
}

#[inline]
fn is_bool_keyword(raw: &str) -> bool {
    raw.eq_ignore_ascii_case("and")
        || raw.eq_ignore_ascii_case("or")
        || raw.eq_ignore_ascii_case("not")
}

#[inline]
fn is_natural_operator(raw: &str) -> bool {
    raw.eq_ignore_ascii_case("is") || raw.eq_ignore_ascii_case("contains")
}

#[inline]
fn is_word_stop(b: u8) -> bool {
    b.is_ascii_whitespace() || b == b'(' || b == b')'
}

fn peek_next_word(rest: &str) -> Option<&str> {
    let mut idx = 0usize;
    let bytes = rest.as_bytes();
    while idx < bytes.len() {
        let ch = rest[idx..].chars().next()?;
        if ch.is_whitespace() || ch == '\u{FEFF}' {
            idx += ch.len_utf8();
        } else {
            break;
        }
    }
    let start = idx;
    while idx < bytes.len() {
        let b = bytes[idx];
        if b < 0x80 {
            if is_word_stop(b) {
                break;
            }
            idx += 1;
        } else {
            let ch = rest[idx..].chars().next()?;
            if ch.is_whitespace() || ch == '\u{FEFF}' {
                break;
            }
            idx += ch.len_utf8();
        }
    }
    (idx > start).then_some(&rest[start..idx])
}

struct QuickTokenScanner<'a> {
    input: &'a str,
    pos: usize,
    expect_operator: bool,
    expect_value: bool,
    after_is_op: bool,
}

impl<'a> Iterator for QuickTokenScanner<'a> {
    type Item = QuickToken<'a>;

    fn next(&mut self) -> Option<Self::Item> {
        let bytes = self.input.as_bytes();
        while self.pos < bytes.len() {
            let ch = self.input[self.pos..].chars().next()?;
            if ch.is_whitespace() || ch == '\u{FEFF}' {
                self.pos += ch.len_utf8();
            } else {
                break;
            }
        }
        if self.pos >= bytes.len() {
            return None;
        }

        let start = self.pos;
        let b = bytes[start];

        // Grouping parentheses.
        if b == b'(' || b == b')' {
            self.pos += 1;
            self.expect_operator = false;
            self.expect_value = false;
            self.after_is_op = false;
            return Some(QuickToken {
                kind: QuickTokenKind::Paren,
                text: &self.input[start..self.pos],
            });
        }

        // Quoted value (`"..."` or `'...'`), handling backslash escapes and unclosed quotes.
        if b == b'"' || b == b'\'' {
            let quote = b;
            let mut idx = start + 1;
            while idx < bytes.len() {
                let cur = bytes[idx];
                if cur == b'\\' && idx + 1 < bytes.len() {
                    let next_ch = self.input[idx + 1..].chars().next()?;
                    idx += 1 + next_ch.len_utf8();
                    continue;
                }
                if cur == quote {
                    idx += 1;
                    break;
                }
                if cur < 0x80 {
                    idx += 1;
                } else {
                    let ch = self.input[idx..].chars().next()?;
                    idx += ch.len_utf8();
                }
            }
            self.pos = idx;
            self.expect_operator = false;
            self.expect_value = false;
            self.after_is_op = false;
            return Some(QuickToken {
                kind: QuickTokenKind::QuotedValue,
                text: &self.input[start..idx],
            });
        }

        // Symbolic boolean operators `&&` / `||`.
        if (b == b'&' || b == b'|') && start + 1 < bytes.len() && bytes[start + 1] == b {
            self.pos += 2;
            self.expect_operator = false;
            self.expect_value = false;
            self.after_is_op = false;
            return Some(QuickToken {
                kind: QuickTokenKind::BooleanOp,
                text: &self.input[start..self.pos],
            });
        }

        // Leading `-` directly before a known field shorthand (e.g. `-tag:draft`).
        if b == b'-' && !self.expect_value {
            let rest = &self.input[start + 1..];
            if let Some(colon) = rest.find(':')
                && !rest[..colon].bytes().any(is_word_stop)
                && is_structured_field_key(&rest[..colon])
            {
                self.pos += 1;
                self.expect_operator = false;
                self.expect_value = false;
                self.after_is_op = false;
                return Some(QuickToken {
                    kind: QuickTokenKind::BooleanOp,
                    text: &self.input[start..self.pos],
                });
            }
        }

        // Read unquoted word up to ASCII whitespace, `(`, `)`, or Unicode whitespace.
        let mut idx = start;
        while idx < bytes.len() {
            let cur = bytes[idx];
            if cur < 0x80 {
                if is_word_stop(cur) {
                    break;
                }
                idx += 1;
            } else {
                let ch = self.input[idx..].chars().next()?;
                if ch.is_whitespace() || ch == '\u{FEFF}' {
                    break;
                }
                idx += ch.len_utf8();
            }
        }
        let word = &self.input[start..idx];

        if self.expect_value {
            if self.after_is_op && word.eq_ignore_ascii_case("not") {
                self.pos = idx;
                self.after_is_op = false;
                return Some(QuickToken {
                    kind: QuickTokenKind::BooleanOp,
                    text: word,
                });
            }
            self.pos = idx;
            self.expect_value = false;
            self.after_is_op = false;
            return Some(QuickToken {
                kind: QuickTokenKind::Value,
                text: word,
            });
        }

        if self.expect_operator && is_natural_operator(word) {
            self.pos = idx;
            self.expect_operator = false;
            self.expect_value = true;
            self.after_is_op = word.eq_ignore_ascii_case("is");
            return Some(QuickToken {
                kind: QuickTokenKind::Operator,
                text: word,
            });
        }
        self.expect_operator = false;

        // Structured field shorthand (`key:` where `key` is a known field, ignoring DOIs / URLs).
        if let Some(colon) = word.find(':') {
            let prefix = &word[..colon];
            if is_structured_field_key(prefix) {
                self.pos = start + colon + 1;
                self.expect_value = true;
                self.after_is_op = false;
                return Some(QuickToken {
                    kind: QuickTokenKind::FieldKey,
                    text: &self.input[start..self.pos],
                });
            }
            self.pos = idx;
            return Some(QuickToken {
                kind: QuickTokenKind::Plain,
                text: word,
            });
        }

        if is_bool_keyword(word) {
            self.pos = idx;
            return Some(QuickToken {
                kind: QuickTokenKind::BooleanOp,
                text: word,
            });
        }

        // Natural-language clause (`field is ...` / `field contains ...`).
        if is_structured_field_key(word)
            && peek_next_word(&self.input[idx..]).is_some_and(is_natural_operator)
        {
            self.pos = idx;
            self.expect_operator = true;
            return Some(QuickToken {
                kind: QuickTokenKind::FieldKey,
                text: word,
            });
        }

        self.pos = idx;
        Some(QuickToken {
            kind: QuickTokenKind::Plain,
            text: word,
        })
    }
}

/// Zero-allocation iterator over structured quick-search tokens in `input`.
pub(crate) fn scan_quick_tokens(input: &str) -> impl Iterator<Item = QuickToken<'_>> {
    QuickTokenScanner {
        input,
        pos: 0,
        expect_operator: false,
        expect_value: false,
        after_is_op: false,
    }
}

/// Fast zero-allocation check returning `true` only when `input` contains at least one
/// structured field clause (shorthand `key:` or natural-language `key is/contains`).
pub(crate) fn has_structured_quick_query(input: &str) -> bool {
    scan_quick_tokens(input).any(|tok| tok.kind == QuickTokenKind::FieldKey)
}

fn render_storage_quota_banner(
    state: &Entity<AppState>,
    quota_msg: &str,
    theme: &ThemeTokens,
) -> gpui::AnyElement {
    let fg = theme.warning_foreground;
    let border = with_alpha(fg, 0.25);
    let btn_border = with_alpha(fg, 0.35);
    let btn_bg = with_alpha(fg, 0.08);
    let btn_hover = with_alpha(fg, 0.16);
    let state_dismiss = state.clone();
    let msg = quota_msg.to_owned();

    div()
        .id("storage-quota-banner")
        .debug_selector(|| "storage-quota-banner".into())
        .flex()
        .flex_wrap()
        .flex_none()
        .w_full()
        .min_w_0()
        .items_center()
        .gap_x(px(8.))
        .gap_y(px(5.))
        .px(px(TAG_FILTER_BAR_PX))
        .py(px(7.))
        .border_b_1()
        .border_color(border)
        .bg(theme.warning)
        .child(icon("alert-triangle", 14., fg))
        .child(
            div()
                .flex_1()
                .min_w_0()
                .text_size(px(12. * theme.scale))
                .font_weight(FontWeight::MEDIUM)
                .text_color(fg)
                .child(msg),
        )
        .child(
            div()
                .id("storage-quota-manage-btn")
                .debug_selector(|| "storage-quota-manage-btn".into())
                .flex()
                .flex_none()
                .h(px(22.))
                .items_center()
                .gap(px(4.))
                .rounded(px(theme.radius_sm))
                .border_1()
                .border_color(btn_border)
                .bg(btn_bg)
                .px(px(8.))
                .cursor_pointer()
                .hover(move |s| s.bg(btn_hover))
                .on_click(move |_: &ClickEvent, _w: &mut Window, cx: &mut App| {
                    #[cfg(not(target_arch = "wasm32"))]
                    {
                        let _ = cx;
                        if let Err(err) =
                            zn_ui_theme::platform::open_external_url(STORAGE_SETTINGS_URL)
                        {
                            log::warn!("failed to open storage settings URL: {err}");
                        }
                    }
                    #[cfg(target_arch = "wasm32")]
                    {
                        cx.open_url(STORAGE_SETTINGS_URL);
                    }
                })
                .child(icon("external-link", 11., fg))
                .child(
                    div()
                        .text_size(px(11.5 * theme.scale))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(fg)
                        .whitespace_nowrap()
                        .child(tr(MsgId::ListManageStorage)),
                ),
        )
        .child(
            div()
                .id("storage-quota-dismiss-btn")
                .debug_selector(|| "storage-quota-dismiss-btn".into())
                .flex()
                .flex_none()
                .size(px(22.))
                .items_center()
                .justify_center()
                .rounded(px(theme.radius_sm))
                .cursor_pointer()
                .tooltip(tag_tooltip(tr(MsgId::ListDismiss)))
                .hover(move |s| s.bg(btn_hover))
                .on_click(move |_: &ClickEvent, _w: &mut Window, cx: &mut App| {
                    state_dismiss.update(cx, |st, cx| st.dismiss_storage_quota_banner(cx));
                })
                .child(icon("x", 12., fg)),
        )
        .into_any_element()
}

fn render_structured_query_bar(
    state: &Entity<AppState>,
    query: &str,
    theme: &ThemeTokens,
) -> gpui::AnyElement {
    let chip_h = (22.0 * theme.scale).round().max(22.0);
    let op_bg = with_alpha(theme.foreground, 0.05);
    let adv_hover_bg = with_alpha(theme.primary, 0.16);
    let state_adv = state.clone();

    let mut tokens_row = div()
        .flex()
        .flex_wrap()
        .flex_1()
        .min_w_0()
        .items_center()
        .gap_x(px(4.))
        .gap_y(px(3.));

    for tok in scan_quick_tokens(query) {
        let el = match tok.kind {
            QuickTokenKind::FieldKey => div()
                .px(px(6.))
                .py(px(1.))
                .rounded(px(theme.radius_sm))
                .border_1()
                .border_color(theme.primary_line)
                .bg(theme.primary_soft)
                .text_size(px(11. * theme.scale))
                .font_weight(FontWeight::MEDIUM)
                .text_color(theme.primary_deep)
                .whitespace_nowrap()
                .child(tok.text.to_owned()),
            QuickTokenKind::Operator => div()
                .px(px(3.))
                .text_size(px(11. * theme.scale))
                .font_weight(FontWeight::MEDIUM)
                .text_color(theme.muted_foreground)
                .whitespace_nowrap()
                .child(tok.text.to_owned()),
            QuickTokenKind::BooleanOp => {
                let text = if is_bool_keyword(tok.text) {
                    tok.text.to_ascii_uppercase()
                } else {
                    tok.text.to_owned()
                };
                div()
                    .px(px(4.))
                    .py(px(1.))
                    .rounded(px(theme.radius_sm))
                    .bg(op_bg)
                    .text_size(px(10.5 * theme.scale))
                    .font_weight(FontWeight::BOLD)
                    .text_color(theme.muted_foreground)
                    .whitespace_nowrap()
                    .child(text)
            }
            QuickTokenKind::Paren => div()
                .px(px(1.))
                .text_size(px(11.5 * theme.scale))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(theme.muted_foreground)
                .whitespace_nowrap()
                .child(tok.text.to_owned()),
            QuickTokenKind::QuotedValue => div()
                .px(px(5.))
                .py(px(1.))
                .rounded(px(theme.radius_sm))
                .border_1()
                .border_color(theme.border_soft)
                .bg(theme.card)
                .text_size(px(11. * theme.scale))
                .text_color(theme.foreground)
                .whitespace_nowrap()
                .child(tok.text.to_owned()),
            QuickTokenKind::Value => div()
                .px(px(2.))
                .text_size(px(11. * theme.scale))
                .font_weight(FontWeight::MEDIUM)
                .text_color(theme.foreground)
                .whitespace_nowrap()
                .child(tok.text.to_owned()),
            QuickTokenKind::Plain => div()
                .px(px(2.))
                .text_size(px(11. * theme.scale))
                .text_color(theme.foreground)
                .whitespace_nowrap()
                .child(tok.text.to_owned()),
        };
        tokens_row = tokens_row.child(el);
    }

    div()
        .id("toolbar-structured-query-bar")
        .debug_selector(|| "toolbar-structured-query-bar".into())
        .flex()
        .flex_wrap()
        .flex_none()
        .w_full()
        .min_w_0()
        .items_center()
        .gap_x(px(8.))
        .gap_y(px(4.))
        .px(px(TAG_FILTER_BAR_PX))
        .py(px(5.))
        .border_b_1()
        .border_color(theme.border_soft)
        .bg(theme.header_tint)
        .child(
            div()
                .flex()
                .flex_none()
                .h(px(chip_h))
                .items_center()
                .gap(px(5.))
                .child(icon("filter", 12., theme.muted_foreground))
                .child(
                    div()
                        .text_size(px(11.5 * theme.scale))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(theme.muted_foreground)
                        .whitespace_nowrap()
                        .child(tr(MsgId::ListStructuredQuery)),
                ),
        )
        .child(tokens_row)
        .child(
            div()
                .id("structured-query-open-advanced")
                .debug_selector(|| "structured-query-open-advanced".into())
                .flex()
                .flex_none()
                .h(px(chip_h))
                .items_center()
                .gap(px(4.))
                .rounded_full()
                .border_1()
                .border_color(theme.primary_line)
                .bg(theme.primary_soft)
                .px(px(8.))
                .cursor_pointer()
                .hover(move |s| s.bg(adv_hover_bg))
                .on_click(move |_: &ClickEvent, _w: &mut Window, cx: &mut App| {
                    state_adv.update(cx, |st, cx| {
                        st.run_menu_action(MenuAction::OpenSavedSearchBuilder, cx);
                    });
                })
                .child(icon("sliders-horizontal", 11., theme.primary_deep))
                .child(
                    div()
                        .text_size(px(11. * theme.scale))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(theme.primary_deep)
                        .whitespace_nowrap()
                        .child(tr(MsgId::ListOpenInAdvancedSearch)),
                ),
        )
        .into_any_element()
}

/// Active search & filter parameters bar shown directly under the item list toolbar whenever a
/// quick search query, an ad-hoc advanced search, a saved search view, structured quick-search
/// tokens, or a storage quota warning banner is active.
///
/// Mirrors the active tag filter bar ("Tagged [chip] Clear") so every active search condition,
/// search scope, and option flag is visible at a glance and can be edited, saved, or dismissed
/// individually without saving the search first.
pub fn render_search_filter_bar(
    this: &ItemsPaneView,
    theme: &ThemeTokens,
    cx: &Context<ItemsPaneView>,
) -> Option<gpui::AnyElement> {
    let (quick_query, qmode, active_adv, has_adv_tree, saved_def, collections, quota_msg, has_structured) = {
        let st = this.state.read(cx);
        let q = st.filter_query.trim().to_owned();
        let adv = st.active_advanced_search.clone();
        let adv_tree = st.active_advanced_search_tree.is_some();
        let saved = match &st.view {
            LibraryView::SavedSearch(k) => st.saved_search_def(k).cloned(),
            _ => None,
        };
        let quota = st.storage_quota_exceeded.clone();
        let structured = st.qmode != QuickSearchMode::Fulltext
            && st.qmode != QuickSearchMode::Semantic
            && has_structured_quick_query(&q);
        if q.is_empty()
            && adv.is_none()
            && !adv_tree
            && saved.is_none()
            && !structured
            && quota.is_none()
        {
            return None;
        }
        (q, st.qmode, adv, adv_tree, saved, st.collections.clone(), quota, structured)
    };

    let has_quick = !quick_query.is_empty();
    let has_adv = active_adv.is_some();
    let has_filter_row = has_quick || has_adv || has_adv_tree || saved_def.is_some();
    let has_removable = has_quick || has_adv || has_adv_tree;

    let mut sections: Vec<gpui::AnyElement> = Vec::with_capacity(3);
    if let Some(ref msg) = quota_msg {
        sections.push(render_storage_quota_banner(&this.state, msg, theme));
    }

    if !has_filter_row {
        if has_structured {
            sections.push(render_structured_query_bar(&this.state, &quick_query, theme));
        }
        return match sections.len() {
            0 => None,
            1 => sections.pop(),
            _ => Some(
                div()
                    .flex()
                    .flex_col()
                    .flex_none()
                    .w_full()
                    .min_w_0()
                    .children(sections)
                    .into_any_element(),
            ),
        };
    }

    let chip_h = (22.0 * theme.scale).round().max(22.0);
    let label_font = 12.0 * theme.scale;
    let chip_font = 11.5 * theme.scale;
    let chip_hover_bg = with_alpha(theme.primary, 0.20);
    let remove_hover_bg = with_alpha(theme.primary, 0.22);
    let neutral_hover_bg = with_alpha(theme.foreground, 0.08);
    let clear_hover_bg = with_alpha(theme.foreground, 0.06);
    let clear_hover_fg = theme.foreground;

    let mut row = div()
        .id("search-filter-bar")
        .debug_selector(|| "search-filter-bar".into())
        .flex()
        .flex_wrap()
        .w_full()
        .min_w_0()
        .items_center()
        .gap_x(px(TAG_FILTER_GAP_X))
        .gap_y(px(4.))
        .px(px(TAG_FILTER_BAR_PX))
        .py(px(6.))
        .border_b_1()
        .border_color(theme.border_soft)
        .bg(theme.header_tint)
        .overflow_hidden();

    let mut has_prev_group = false;

    // 1. Quick search scope + query chip
    if has_quick {
        has_prev_group = true;
        let qmode_chip_label = localized_qmode_label(qmode);
        let summary = format!("{qmode_chip_label}: \"{quick_query}\"");
        let tip = zn_ui_theme::tf(
            MsgId::ListSearchingInTooltip,
            &[
                ("mode", zn_i18n::Arg::Text(&qmode_chip_label)),
                ("query", zn_i18n::Arg::Text(&quick_query)),
            ],
        );
        let state_scope = this.state.clone();
        let state_rm = this.state.clone();
        let input_rm = this.search_input.clone();

        row = row.child(
            div()
                .flex()
                .flex_none()
                .h(px(chip_h))
                .items_center()
                .gap(px(5.))
                .child(icon(
                    if qmode == QuickSearchMode::Semantic {
                        "sparkles"
                    } else {
                        "search"
                    },
                    13.,
                    if qmode == QuickSearchMode::Semantic {
                        theme.primary
                    } else {
                        theme.muted_foreground
                    },
                ))
                .child(
                    div()
                        .text_size(px(label_font))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(theme.muted_foreground)
                        .whitespace_nowrap()
                        .child(tr(MsgId::CommonSearch)),
                ),
        );

        let remove_btn = div()
            .id("quick-search-filter-remove")
            .debug_selector(|| "quick-search-filter-remove".into())
            .flex()
            .flex_none()
            .size(px(16.))
            .items_center()
            .justify_center()
            .rounded_full()
            .cursor_pointer()
            .hover(move |s| s.bg(remove_hover_bg))
            .on_click(move |_: &ClickEvent, _w: &mut Window, cx: &mut App| {
                cx.stop_propagation();
                input_rm.update(cx, |inp, cx| inp.set_text("", cx));
                state_rm.update(cx, |st, cx| st.set_filter_query(String::new(), cx));
            })
            .child(icon("x", 10., theme.primary_deep));

        row = row.child(
            div()
                .id("quick-search-filter-chip")
                .debug_selector(|| "quick-search-filter-chip".into())
                .flex()
                .flex_none()
                .h(px(chip_h))
                .max_w(px(280.))
                .items_center()
                .gap(px(4.))
                .rounded_full()
                .border_1()
                .border_color(theme.primary_line)
                .bg(theme.primary_tint)
                .pl(px(8.))
                .pr(px(4.))
                .cursor_pointer()
                .hover(move |s| s.bg(chip_hover_bg))
                .tooltip(tag_tooltip(tip))
                .on_click(move |ev: &ClickEvent, _w: &mut Window, cx: &mut App| {
                    state_scope.update(cx, |st, cx| {
                        let items = quick_search_mode_menu(st);
                        st.open_popup_menu(ev.position(), 236., items, cx);
                    });
                })
                .child(
                    div()
                        .min_w_0()
                        .max_w(px(244.))
                        .overflow_hidden()
                        .whitespace_nowrap()
                        .text_ellipsis()
                        .text_size(px(chip_font))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(theme.primary_deep)
                        .child(summary),
                )
                .child(remove_btn),
        );
    }

    // 2. Active ad-hoc advanced search chips (run without saving)
    if let Some(ref adv) = active_adv {
        if has_prev_group {
            row = row.child(v_divider(14., theme));
        }
        has_prev_group = true;

        row = row.child(
            div()
                .flex()
                .flex_none()
                .h(px(chip_h))
                .items_center()
                .gap(px(5.))
                .child(icon("sliders-horizontal", 13., theme.muted_foreground))
                .child(
                    div()
                        .text_size(px(label_font))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(theme.muted_foreground)
                        .whitespace_nowrap()
                        .child(tr(MsgId::ListAdvanced)),
                ),
        );

        if adv.conditions.len() > 1 {
            let state_mode = this.state.clone();
            let mode_label = if adv.match_all {
                tr(MsgId::ListMatchAll)
            } else {
                tr(MsgId::ListMatchAny)
            };
            let mode_tip = if adv.match_all {
                tr(MsgId::ListMatchingAllTip)
            } else {
                tr(MsgId::ListMatchingAnyTip)
            };
            row = row.child(
                div()
                    .id("adv-filter-match-mode")
                    .debug_selector(|| "adv-filter-match-mode".into())
                    .flex()
                    .flex_none()
                    .h(px(chip_h))
                    .items_center()
                    .rounded_full()
                    .border_1()
                    .border_color(theme.border)
                    .bg(theme.card)
                    .px(px(8.))
                    .cursor_pointer()
                    .hover(move |s| s.bg(neutral_hover_bg))
                    .tooltip(tag_tooltip(mode_tip))
                    .on_click(move |_: &ClickEvent, _w: &mut Window, cx: &mut App| {
                        state_mode.update(cx, |st, cx| st.toggle_advanced_search_match_all(cx));
                    })
                    .child(
                        div()
                            .text_size(px(chip_font))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(theme.muted_foreground)
                            .whitespace_nowrap()
                            .child(mode_label),
                    ),
            );
        }

        if has_adv_tree {
            let state_edit_tree = this.state.clone();
            row = row.child(
                div()
                    .id("adv-filter-tree-chip")
                    .debug_selector(|| "adv-filter-tree-chip".into())
                    .flex()
                    .flex_none()
                    .h(px(chip_h))
                    .items_center()
                    .rounded_full()
                    .border_1()
                    .border_color(theme.primary_line)
                    .bg(theme.primary_tint)
                    .px(px(8.))
                    .cursor_pointer()
                    .hover(move |s| s.bg(chip_hover_bg))
                    .on_click(move |_: &ClickEvent, _w: &mut Window, cx: &mut App| {
                        state_edit_tree.update(cx, |st, cx| {
                            st.run_menu_action(MenuAction::OpenSavedSearchBuilder, cx);
                        });
                    })
                    .child(
                        div()
                            .text_size(px(chip_font))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(theme.primary_deep)
                            .whitespace_nowrap()
                            .child(tr(MsgId::ListNestedConditions)),
                    ),
            );
        }

        for (idx, cond) in adv.conditions.iter().enumerate() {
            let summary = saved_search_full::format_condition_summary(cond, &collections);
            let tip = zn_ui_theme::tf(
                MsgId::ListClickToEditTip,
                &[("summary", zn_i18n::Arg::Text(&summary))],
            );
            let state_edit = this.state.clone();
            let state_rm = this.state.clone();

            let remove_btn = div()
                .id(SharedString::from(format!("adv-filter-chip-remove-{idx}")))
                .debug_selector(move || format!("adv-filter-chip-remove-{idx}"))
                .flex()
                .flex_none()
                .size(px(16.))
                .items_center()
                .justify_center()
                .rounded_full()
                .cursor_pointer()
                .hover(move |s| s.bg(remove_hover_bg))
                .on_click(move |_: &ClickEvent, _w: &mut Window, cx: &mut App| {
                    cx.stop_propagation();
                    state_rm.update(cx, |st, cx| st.remove_advanced_search_condition(idx, cx));
                })
                .child(icon("x", 10., theme.primary_deep));

            row = row.child(
                div()
                    .id(SharedString::from(format!("adv-filter-chip-{idx}")))
                    .debug_selector(move || format!("adv-filter-chip-{idx}"))
                    .flex()
                    .flex_none()
                    .h(px(chip_h))
                    .max_w(px(280.))
                    .items_center()
                    .gap(px(4.))
                    .rounded_full()
                    .border_1()
                    .border_color(theme.primary_line)
                    .bg(theme.primary_tint)
                    .pl(px(8.))
                    .pr(px(4.))
                    .cursor_pointer()
                    .hover(move |s| s.bg(chip_hover_bg))
                    .tooltip(tag_tooltip(tip))
                    .on_click(move |_: &ClickEvent, _w: &mut Window, cx: &mut App| {
                        state_edit.update(cx, |st, cx| {
                            st.run_menu_action(MenuAction::OpenSavedSearchBuilder, cx);
                        });
                    })
                    .child(
                        div()
                            .min_w_0()
                            .max_w(px(244.))
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .text_ellipsis()
                            .text_size(px(chip_font))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(theme.primary_deep)
                            .child(summary),
                    )
                    .child(remove_btn),
            );
        }

        for (idx, (flag, opt_label)) in saved_search_full::format_option_chips(adv.options)
            .into_iter()
            .enumerate()
        {
            let state_rm = this.state.clone();
            let remove_btn = div()
                .id(SharedString::from(format!("adv-filter-opt-remove-{idx}")))
                .debug_selector(move || format!("adv-filter-opt-remove-{idx}"))
                .flex()
                .flex_none()
                .size(px(16.))
                .items_center()
                .justify_center()
                .rounded_full()
                .cursor_pointer()
                .hover(move |s| s.bg(neutral_hover_bg))
                .on_click(move |_: &ClickEvent, _w: &mut Window, cx: &mut App| {
                    cx.stop_propagation();
                    state_rm.update(cx, |st, cx| st.disable_advanced_search_option(flag, cx));
                })
                .child(icon("x", 10., theme.muted_foreground));

            let state_edit = this.state.clone();
            row = row.child(
                div()
                    .id(SharedString::from(format!("adv-filter-opt-{idx}")))
                    .debug_selector(move || format!("adv-filter-opt-{idx}"))
                    .flex()
                    .flex_none()
                    .h(px(chip_h))
                    .items_center()
                    .gap(px(4.))
                    .rounded_full()
                    .border_1()
                    .border_color(theme.border)
                    .bg(theme.card)
                    .pl(px(8.))
                    .pr(px(4.))
                    .cursor_pointer()
                    .hover(move |s| s.bg(neutral_hover_bg))
                    .on_click(move |_: &ClickEvent, _w: &mut Window, cx: &mut App| {
                        state_edit.update(cx, |st, cx| {
                            st.run_menu_action(MenuAction::OpenSavedSearchBuilder, cx);
                        });
                    })
                    .child(
                        div()
                            .text_size(px(chip_font))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(theme.foreground)
                            .whitespace_nowrap()
                            .child(opt_label),
                    )
                    .child(remove_btn),
            );
        }

        let state_edit_btn = this.state.clone();
        row = row.child(
            div()
                .id("adv-filter-edit")
                .debug_selector(|| "adv-filter-edit".into())
                .flex()
                .flex_none()
                .h(px(chip_h))
                .items_center()
                .rounded_full()
                .px(px(7.))
                .cursor_pointer()
                .text_color(theme.primary_deep)
                .hover(move |s| s.bg(clear_hover_bg))
                .on_click(move |_: &ClickEvent, _w: &mut Window, cx: &mut App| {
                    state_edit_btn.update(cx, |st, cx| {
                        st.run_menu_action(MenuAction::OpenSavedSearchBuilder, cx);
                    });
                })
                .child(
                    div()
                        .text_size(px(chip_font))
                        .font_weight(FontWeight::MEDIUM)
                        .whitespace_nowrap()
                        .child(tr(MsgId::CommonEdit)),
                ),
        );

        let state_save_btn = this.state.clone();
        row = row.child(
            div()
                .id("adv-filter-save")
                .debug_selector(|| "adv-filter-save".into())
                .flex()
                .flex_none()
                .h(px(chip_h))
                .items_center()
                .rounded_full()
                .px(px(7.))
                .cursor_pointer()
                .text_color(theme.primary_deep)
                .hover(move |s| s.bg(clear_hover_bg))
                .on_click(move |_: &ClickEvent, _w: &mut Window, cx: &mut App| {
                    state_save_btn.update(cx, |st, cx| {
                        st.run_menu_action(MenuAction::OpenSavedSearchBuilderForSave, cx);
                    });
                })
                .child(
                    div()
                        .text_size(px(chip_font))
                        .font_weight(FontWeight::MEDIUM)
                        .whitespace_nowrap()
                        .child(tr(MsgId::ListSaveEllipsis)),
                ),
        );
    }

    // 3. Active Saved Search view parameters
    if let Some(ref def) = saved_def {
        if has_prev_group {
            row = row.child(v_divider(14., theme));
        }

        let ss_key = def.key.clone();
        let ss_name = def.name.clone();
        row = row.child(
            div()
                .flex()
                .flex_none()
                .h(px(chip_h))
                .max_w(px(180.))
                .items_center()
                .gap(px(5.))
                .child(icon("search", 13., theme.muted_foreground))
                .child(
                    div()
                        .min_w_0()
                        .overflow_hidden()
                        .whitespace_nowrap()
                        .text_ellipsis()
                        .text_size(px(label_font))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(theme.muted_foreground)
                        .child(ss_name),
                ),
        );

        if def.conditions.len() > 1 {
            let mode_label = if def.match_all {
                tr(MsgId::ListMatchAll)
            } else {
                tr(MsgId::ListMatchAny)
            };
            row = row.child(
                div()
                    .flex()
                    .flex_none()
                    .h(px(chip_h))
                    .items_center()
                    .rounded_full()
                    .border_1()
                    .border_color(theme.border)
                    .bg(theme.card)
                    .px(px(8.))
                    .child(
                        div()
                            .text_size(px(chip_font))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(theme.muted_foreground)
                            .whitespace_nowrap()
                            .child(mode_label),
                    ),
            );
        }

        for (idx, cond) in def.conditions.iter().enumerate() {
            let summary = saved_search_full::format_condition_summary(cond, &collections);
            let tip = zn_ui_theme::tf(
                MsgId::ListClickToEditSavedSearchTip,
                &[("summary", zn_i18n::Arg::Text(&summary))],
            );
            let state_edit = this.state.clone();
            let key_c = ss_key.clone();
            row = row.child(
                div()
                    .id(SharedString::from(format!("saved-search-chip-{idx}")))
                    .debug_selector(move || format!("saved-search-chip-{idx}"))
                    .flex()
                    .flex_none()
                    .h(px(chip_h))
                    .max_w(px(260.))
                    .items_center()
                    .rounded_full()
                    .border_1()
                    .border_color(theme.primary_line)
                    .bg(theme.primary_tint)
                    .px(px(8.))
                    .cursor_pointer()
                    .hover(move |s| s.bg(chip_hover_bg))
                    .tooltip(tag_tooltip(tip))
                    .on_click(move |_: &ClickEvent, _w: &mut Window, cx: &mut App| {
                        let k = key_c.clone();
                        state_edit.update(cx, |st, cx| {
                            st.run_menu_action(MenuAction::EditSavedSearch(k), cx);
                        });
                    })
                    .child(
                        div()
                            .min_w_0()
                            .max_w(px(244.))
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .text_ellipsis()
                            .text_size(px(chip_font))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(theme.primary_deep)
                            .child(summary),
                    ),
            );
        }

        for (idx, (_flag, opt_label)) in saved_search_full::format_option_chips(def.options)
            .into_iter()
            .enumerate()
        {
            let state_edit = this.state.clone();
            let key_c = ss_key.clone();
            row = row.child(
                div()
                    .id(SharedString::from(format!("saved-search-opt-{idx}")))
                    .debug_selector(move || format!("saved-search-opt-{idx}"))
                    .flex()
                    .flex_none()
                    .h(px(chip_h))
                    .items_center()
                    .rounded_full()
                    .border_1()
                    .border_color(theme.border)
                    .bg(theme.card)
                    .px(px(8.))
                    .cursor_pointer()
                    .hover(move |s| s.bg(neutral_hover_bg))
                    .on_click(move |_: &ClickEvent, _w: &mut Window, cx: &mut App| {
                        let k = key_c.clone();
                        state_edit.update(cx, |st, cx| {
                            st.run_menu_action(MenuAction::EditSavedSearch(k), cx);
                        });
                    })
                    .child(
                        div()
                            .text_size(px(chip_font))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(theme.foreground)
                            .whitespace_nowrap()
                            .child(opt_label),
                    ),
            );
        }

        let state_edit_ss = this.state.clone();
        row = row.child(
            div()
                .id("saved-search-edit")
                .debug_selector(|| "saved-search-edit".into())
                .flex()
                .flex_none()
                .h(px(chip_h))
                .items_center()
                .rounded_full()
                .px(px(7.))
                .cursor_pointer()
                .text_color(theme.primary_deep)
                .hover(move |s| s.bg(clear_hover_bg))
                .on_click(move |_: &ClickEvent, _w: &mut Window, cx: &mut App| {
                    let k = ss_key.clone();
                    state_edit_ss.update(cx, |st, cx| {
                        st.run_menu_action(MenuAction::EditSavedSearch(k), cx);
                    });
                })
                .child(
                    div()
                        .text_size(px(chip_font))
                        .font_weight(FontWeight::MEDIUM)
                        .whitespace_nowrap()
                        .child(tr(MsgId::CommonEdit)),
                ),
        );
    }

    if has_removable {
        let state_clear = this.state.clone();
        let input_clear = this.search_input.clone();
        row = row.child(
            div()
                .id("search-filter-clear")
                .debug_selector(|| "search-filter-clear".into())
                .flex()
                .flex_none()
                .h(px(chip_h))
                .items_center()
                .rounded_full()
                .px(px(7.))
                .cursor_pointer()
                .text_color(theme.muted_foreground)
                .hover(move |s| s.bg(clear_hover_bg).text_color(clear_hover_fg))
                .on_click(move |_: &ClickEvent, _w: &mut Window, cx: &mut App| {
                    input_clear.update(cx, |inp, cx| inp.set_text("", cx));
                    state_clear.update(cx, |st, cx| st.clear_search_filters(cx));
                })
                .child(
                    div()
                        .text_size(px(chip_font))
                        .font_weight(FontWeight::MEDIUM)
                        .whitespace_nowrap()
                        .child(tr(MsgId::ListClear)),
                ),
        );
    }

    if this.state.read(cx).ranked_results_shown() {
        let state = this.state.clone();
        let st = state.read(cx);
        let label = match &st.results_sort {
            None => tr(MsgId::ListBestMatch),
            Some(level) => format!("{} {}", st.sort_key_label(&level.key), st.sort_dir_label(level)).into(),
        };
        row = row.child(div().flex_1()).child(
            div()
                .id("sort-results")
                .debug_selector(|| "sort-results".into())
                .flex()
                .flex_none()
                .h(px(chip_h))
                .items_center()
                .gap(px(4.))
                .rounded_full()
                .px(px(7.))
                .cursor_pointer()
                .text_color(theme.muted_foreground)
                .hover(move |s| s.bg(clear_hover_bg).text_color(clear_hover_fg))
                .on_click({
                    let state = state.clone();
                    move |ev: &ClickEvent, _: &mut Window, cx: &mut App| {
                        state.update(cx, |st, cx| {
                            let items = crate::menus::sort_results_menu(st);
                            st.open_popup_menu(ev.position(), 208., items, cx);
                        });
                    }
                })
                .child(icon("arrow-down-up", 12., theme.muted_foreground))
                .child(
                    div()
                        .text_size(px(chip_font))
                        .font_weight(FontWeight::MEDIUM)
                        .whitespace_nowrap()
                        .child(label),
                ),
        );
    }

    sections.push(row.into_any_element());
    if has_structured {
        sections.push(render_structured_query_bar(&this.state, &quick_query, theme));
    }

    match sections.len() {
        0 => None,
        1 => sections.pop(),
        _ => Some(
            div()
                .flex()
                .flex_col()
                .flex_none()
                .w_full()
                .min_w_0()
                .children(sections)
                .into_any_element(),
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quick_token_scanner_classifies_shorthands_and_boolean_ops() {
        fn collect(q: &str) -> Vec<(QuickTokenKind, &str)> {
            scan_quick_tokens(q).map(|t| (t.kind, t.text)).collect()
        }

        assert!(has_structured_quick_query("by:smith after:2020"));
        assert_eq!(
            collect(r#"by:smith and after:2020 or not tag:"to read""#),
            vec![
                (QuickTokenKind::FieldKey, "by:"),
                (QuickTokenKind::Value, "smith"),
                (QuickTokenKind::BooleanOp, "and"),
                (QuickTokenKind::FieldKey, "after:"),
                (QuickTokenKind::Value, "2020"),
                (QuickTokenKind::BooleanOp, "or"),
                (QuickTokenKind::BooleanOp, "not"),
                (QuickTokenKind::FieldKey, "tag:"),
                (QuickTokenKind::QuotedValue, r#""to read""#),
            ]
        );

        assert_eq!(
            collect(r#"creator is lovelace and title contains "analytical engine""#),
            vec![
                (QuickTokenKind::FieldKey, "creator"),
                (QuickTokenKind::Operator, "is"),
                (QuickTokenKind::Value, "lovelace"),
                (QuickTokenKind::BooleanOp, "and"),
                (QuickTokenKind::FieldKey, "title"),
                (QuickTokenKind::Operator, "contains"),
                (QuickTokenKind::QuotedValue, r#""analytical engine""#),
            ]
        );

        assert_eq!(
            collect("(venue:neurips or journal:nature) && year:2024"),
            vec![
                (QuickTokenKind::Paren, "("),
                (QuickTokenKind::FieldKey, "venue:"),
                (QuickTokenKind::Value, "neurips"),
                (QuickTokenKind::BooleanOp, "or"),
                (QuickTokenKind::FieldKey, "journal:"),
                (QuickTokenKind::Value, "nature"),
                (QuickTokenKind::Paren, ")"),
                (QuickTokenKind::BooleanOp, "&&"),
                (QuickTokenKind::FieldKey, "year:"),
                (QuickTokenKind::Value, "2024"),
            ]
        );

        assert_eq!(
            collect("doi:10.1000/foo:bar"),
            vec![
                (QuickTokenKind::FieldKey, "doi:"),
                (QuickTokenKind::Value, "10.1000/foo:bar"),
            ]
        );

        assert_eq!(
            collect("-tag:draft"),
            vec![
                (QuickTokenKind::BooleanOp, "-"),
                (QuickTokenKind::FieldKey, "tag:"),
                (QuickTokenKind::Value, "draft"),
            ]
        );

        assert_eq!(
            collect("creator is not smith"),
            vec![
                (QuickTokenKind::FieldKey, "creator"),
                (QuickTokenKind::Operator, "is"),
                (QuickTokenKind::BooleanOp, "not"),
                (QuickTokenKind::Value, "smith"),
            ]
        );

        assert!(has_structured_quick_query("author:turing"));
        assert!(has_structured_quick_query("before:1999"));
        assert!(has_structured_quick_query("type:book"));
        assert!(has_structured_quick_query("publication:Nature"));
        assert!(has_structured_quick_query(r#"collection:"ML Papers""#));
    }

    #[test]
    fn quick_token_scanner_ignores_dois_urls_and_plain_text() {
        for plain in [
            "",
            "   ",
            "10.1000/foo:bar",
            "https://example.com/path:123",
            "http://doi.org/10.1000/foo:bar",
            "war and peace",
            "this is a title",
            "12:30 meeting",
            "self-attention",
            "-2020",
            "\"quoted phrase\"",
            "unknown:value",
            "title",
        ] {
            assert!(
                !has_structured_quick_query(plain),
                "expected plain query (not structured) for {plain:?}"
            );
        }

        let doi_tokens: Vec<_> = scan_quick_tokens("10.1000/foo:bar").collect();
        assert_eq!(
            doi_tokens,
            vec![QuickToken {
                kind: QuickTokenKind::Plain,
                text: "10.1000/foo:bar",
            }]
        );

        let url_tokens: Vec<_> = scan_quick_tokens("https://example.com/a:b").collect();
        assert_eq!(
            url_tokens,
            vec![QuickToken {
                kind: QuickTokenKind::Plain,
                text: "https://example.com/a:b",
            }]
        );
    }

    #[test]
    fn quick_token_scanner_handles_utf8_and_unclosed_quotes() {
        let tokens: Vec<_> = scan_quick_tokens(r#"title:"日本語 test"#).collect();
        assert_eq!(
            tokens,
            vec![
                QuickToken {
                    kind: QuickTokenKind::FieldKey,
                    text: "title:",
                },
                QuickToken {
                    kind: QuickTokenKind::QuotedValue,
                    text: r#""日本語 test"#,
                },
            ]
        );
    }
}
