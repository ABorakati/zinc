use std::collections::HashMap;

use gpui::{
    App, ClickEvent, Context, CursorStyle, Entity, FocusHandle, Focusable, FontWeight,
    IntoElement, MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent, Render, SharedString,
    Window, actions, div, prelude::*, px, rgba,
};
use zn_ui_chrome::{OverlayHostView, SidebarView, TopBarView};
use zn_ui_itempane::ItemPaneView;
use zn_ui_list::ItemsPaneView;
use zn_ui_reader::ReaderView;
use zn_ui_settings::SettingsView;
use zn_ui_state::{ActiveDialog, ActiveTab, AppState, MenuAction, SyncState};
use zn_ui_theme::{ThemeTokens, format_number, hot_call, icon, mix_hsla, with_alpha};

use crate::layout_editor::{DockLayoutState, PaneLayoutPreset, PaneSlot, PresetPaneEffect};

actions!(
    zinc_app,
    [
        Quit,
        OpenSettings,
        ToggleSidebar,
        ToggleItemPane,
        ToggleMenubar,
        DismissOverlay,
        ToggleLayoutEdit,
        OpenShortcutHelp,
        SyncNow,
        OpenSyncStatus,
    ]
);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DragTarget {
    Sidebar,
    Inspector,
}

#[derive(Debug, Clone, Copy, PartialEq)]
struct DragSplit {
    target: DragTarget,
    sign: f32,
    start_x: f32,
    start_w: f32,
}

pub struct ZincApp {
    state: Entity<AppState>,
    top_bar: Entity<TopBarView>,
    sidebar: Entity<SidebarView>,
    items_pane: Entity<ItemsPaneView>,
    item_pane: Entity<ItemPaneView>,
    settings_view: Entity<SettingsView>,
    overlay_host: Entity<OverlayHostView>,
    reader_views: HashMap<String, Entity<ReaderView>>,
    focus_handle: FocusHandle,
    drag_split: Option<DragSplit>,
    dock_layout: DockLayoutState,
}

impl ZincApp {
    pub fn new(state: Entity<AppState>, cx: &mut Context<Self>) -> Self {
        let is_demo = state.read(cx).is_demo;
        let top_bar = cx.new(|cx| TopBarView::new(state.clone(), cx));
        let sidebar = cx.new(|cx| SidebarView::new(state.clone(), cx));
        let items_pane = cx.new(|cx| ItemsPaneView::new(state.clone(), cx));
        let item_pane = cx.new(|cx| ItemPaneView::new(state.clone(), cx));
        let settings_view = cx.new(|cx| SettingsView::new(state.clone(), cx));
        let overlay_host = cx.new(|cx| OverlayHostView::new(state.clone(), cx));

        cx.observe(&state, |this, state, cx| {
            this.sync_reader_views(&state, cx);
            crate::sync_native_window_theme(cx.global::<ThemeTokens>());
            let drag = state.update(cx, |st, _| st.pending_drag_out.take());
            if let Some((plain, html)) = drag {
                let _ = crate::win_native::begin_ole_quick_copy_drag(&plain, &html);
            }
            cx.notify();
        })
        .detach();

        let mut app = Self {
            state: state.clone(),
            top_bar,
            sidebar,
            items_pane,
            item_pane,
            settings_view,
            overlay_host,
            reader_views: HashMap::new(),
            focus_handle: cx.focus_handle(),
            drag_split: None,
            dock_layout: DockLayoutState::new(is_demo),
        };
        app.sync_reader_views(&state, cx);
        app
    }

    fn sync_reader_views(&mut self, state: &Entity<AppState>, cx: &mut Context<Self>) {
        let tabs = state.read(cx).reader_tabs.clone();
        let live_ids: std::collections::HashSet<&str> = tabs.iter().map(|t| t.id.as_str()).collect();
        self.reader_views.retain(|k, _| live_ids.contains(k.as_str()));

        for tab in tabs {
            if !self.reader_views.contains_key(&tab.id) {
                let st = state.clone();
                let id = tab.id.clone();
                let title = tab.title.clone();
                let path = tab.file_path.clone();
                let rv = cx.new(|cx| ReaderView::new(id.clone(), title, path, st, cx));
                self.reader_views.insert(tab.id, rv);
            }
        }
    }

    fn apply_preset_effect(&mut self, effect: PresetPaneEffect, cx: &mut Context<Self>) {
        self.state.update(cx, |s, cx| {
            if let Some(left) = effect.left_open {
                s.left_open = left;
            }
            if let Some(right) = effect.right_open {
                s.right_open = right;
            }
            if let Some(sw) = effect.sidebar_width {
                s.sidebar_width = sw;
            }
            if let Some(iw) = effect.itempane_width {
                s.itempane_width = iw;
            }
            s.save_prefs_now();
            cx.notify();
        });
    }

    fn toggle_layout_edit(&mut self, cx: &mut Context<Self>) {
        self.dock_layout.edit_mode = !self.dock_layout.edit_mode;
        if self.dock_layout.edit_mode {
            self.state.update(cx, |s, cx| {
                s.active_tab = ActiveTab::Library;
                cx.notify();
            });
        }
        cx.notify();
    }

    fn on_open_settings(&mut self, _: &OpenSettings, _: &mut Window, cx: &mut Context<Self>) {
        self.state.update(cx, |s, cx| s.open_settings(None, cx));
    }

    fn on_toggle_sidebar(&mut self, _: &ToggleSidebar, _: &mut Window, cx: &mut Context<Self>) {
        self.state.update(cx, |s, cx| {
            s.left_open = !s.left_open;
            s.save_prefs_now();
            cx.notify();
        });
    }

    fn on_toggle_item_pane(&mut self, _: &ToggleItemPane, _: &mut Window, cx: &mut Context<Self>) {
        self.state.update(cx, |s, cx| {
            s.right_open = !s.right_open;
            s.save_prefs_now();
            cx.notify();
        });
    }

    fn on_toggle_menubar(&mut self, _: &ToggleMenubar, _: &mut Window, cx: &mut Context<Self>) {
        self.state.update(cx, |s, cx| {
            s.show_menubar = !s.show_menubar;
            cx.notify();
        });
    }

    fn on_toggle_layout_edit(
        &mut self,
        _: &ToggleLayoutEdit,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.toggle_layout_edit(cx);
    }

    fn on_open_shortcut_help(
        &mut self,
        _: &OpenShortcutHelp,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.state.update(cx, |s, cx| {
            s.open_dialog = Some(ActiveDialog::ShortcutHelp);
            cx.notify();
        });
    }

    fn on_sync_now(&mut self, _: &SyncNow, _: &mut Window, cx: &mut Context<Self>) {
        self.state.update(cx, |s, cx| {
            s.run_menu_action(MenuAction::SyncNow, cx);
        });
    }

    fn on_open_sync_status(
        &mut self,
        _: &OpenSyncStatus,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.state.update(cx, |s, cx| {
            s.open_dialog = Some(ActiveDialog::SyncStatus);
            cx.notify();
        });
    }

    fn on_dismiss_overlay(&mut self, _: &DismissOverlay, _: &mut Window, cx: &mut Context<Self>) {
        let mut closed_overlay = false;
        self.state.update(cx, |s, cx| {
            if s.open_menu.take().is_some() || s.open_dialog.take().is_some() {
                closed_overlay = true;
                cx.notify();
            }
        });
        if !closed_overlay && self.dock_layout.edit_mode {
            self.dock_layout.edit_mode = false;
            cx.notify();
        }
    }

    fn start_split_drag(
        &mut self,
        target: DragTarget,
        sign: f32,
        ev: &MouseDownEvent,
        cx: &mut Context<Self>,
    ) {
        let start_w = {
            let st = self.state.read(cx);
            match target {
                DragTarget::Sidebar => st.sidebar_width,
                DragTarget::Inspector => st.itempane_width,
            }
        };
        self.drag_split = Some(DragSplit {
            target,
            sign,
            start_x: f32::from(ev.position.x),
            start_w,
        });
        cx.notify();
    }

    fn on_drag_move(&mut self, ev: &MouseMoveEvent, _: &mut Window, cx: &mut Context<Self>) {
        let Some(drag) = self.drag_split else {
            return;
        };
        let dx = (f32::from(ev.position.x) - drag.start_x) * drag.sign;
        match drag.target {
            DragTarget::Sidebar => {
                let next = (drag.start_w + dx).clamp(170.0, 440.0);
                self.state.update(cx, |s, cx| {
                    s.sidebar_width = next;
                    cx.notify();
                });
            }
            DragTarget::Inspector => {
                let next = (drag.start_w + dx).clamp(260.0, 620.0);
                self.state.update(cx, |s, cx| {
                    s.itempane_width = next;
                    cx.notify();
                });
            }
        }
    }

    fn on_drag_end(&mut self, _: &MouseUpEvent, _: &mut Window, cx: &mut Context<Self>) {
        if self.drag_split.take().is_some() {
            self.state.update(cx, |s, _cx| s.save_prefs_now());
            cx.notify();
        }
    }

    fn render_layout_edit_bar(
        &self,
        left_open: bool,
        right_open: bool,
        itempane_w: f32,
        theme: &ThemeTokens,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let active_preset = self
            .dock_layout
            .active_preset(left_open, right_open, itempane_w);
        let pill_hover = with_alpha(theme.foreground, 0.06);
        let active_pill_bg = theme.primary;
        let active_pill_fg = theme.primary_foreground;
        let chip_bg = theme.card;
        let chip_border = with_alpha(theme.primary, 0.24);
        let bar_bg = mix_hsla(theme.primary, 0.08, theme.card);

        let mut presets_row = div()
            .flex()
            .flex_wrap()
            .items_center()
            .gap(px(4.));

        for &preset in PaneLayoutPreset::ALL {
            let is_active = active_preset == Some(preset);
            let id: SharedString = format!("layout-preset-{}", preset.id()).into();
            presets_row = presets_row.child(
                div()
                    .id(id)
                    .flex()
                    .flex_none()
                    .h(px(24.))
                    .items_center()
                    .rounded_full()
                    .border_1()
                    .border_color(if is_active {
                        theme.primary
                    } else {
                        theme.border
                    })
                    .bg(if is_active {
                        active_pill_bg
                    } else {
                        chip_bg
                    })
                    .px(px(9.))
                    .cursor_pointer()
                    .when(!is_active, |d| d.hover(move |s| s.bg(pill_hover)))
                    .on_click(cx.listener(move |this, _: &ClickEvent, _w, cx| {
                        let effect = this.dock_layout.apply_preset(preset);
                        this.apply_preset_effect(effect, cx);
                    }))
                    .child(
                        div()
                            .text_size(px(11.5 * theme.scale))
                            .font_weight(if is_active {
                                FontWeight::SEMIBOLD
                            } else {
                                FontWeight::MEDIUM
                            })
                            .text_color(if is_active {
                                active_pill_fg
                            } else {
                                theme.foreground
                            })
                            .whitespace_nowrap()
                            .child(preset.label()),
                    ),
            );
        }

        let mut panes_row = div().flex().flex_wrap().items_center().gap(px(6.));
        for (idx, &slot) in self.dock_layout.order.iter().enumerate() {
            let can_left = idx > 0;
            let can_right = idx + 1 < self.dock_layout.order.len();
            let visible = match slot {
                PaneSlot::Sidebar => left_open,
                PaneSlot::ItemList => true,
                PaneSlot::Inspector => right_open,
            };

            let mut chip = div()
                .flex()
                .flex_none()
                .h(px(26.))
                .items_center()
                .gap(px(4.))
                .rounded(px(7.))
                .border_1()
                .border_color(if visible { chip_border } else { theme.border })
                .bg(if visible {
                    chip_bg
                } else {
                    with_alpha(theme.muted, 0.70)
                })
                .px(px(6.))
                .child(
                    div()
                        .id(("layout-move-left", idx))
                        .flex()
                        .size(px(18.))
                        .items_center()
                        .justify_center()
                        .rounded(px(4.))
                        .when(can_left, |d| {
                            d.cursor_pointer()
                                .hover(move |s| s.bg(pill_hover))
                                .on_click(cx.listener(move |this, _: &ClickEvent, _w, cx| {
                                    if this.dock_layout.move_left(slot) {
                                        cx.notify();
                                    }
                                }))
                        })
                        .when(!can_left, |d| d.opacity(0.30))
                        .child(
                            div()
                                .text_size(px(11.5 * theme.scale))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(theme.foreground)
                                .child("←"),
                        ),
                )
                .child(icon(
                    slot.icon(),
                    12.,
                    if visible {
                        theme.primary_deep
                    } else {
                        theme.muted_foreground
                    },
                ))
                .child(
                    div()
                        .text_size(px(11.5 * theme.scale))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(if visible {
                            theme.foreground
                        } else {
                            theme.muted_foreground
                        })
                        .whitespace_nowrap()
                        .child(slot.label()),
                )
                .child(
                    div()
                        .id(("layout-move-right", idx))
                        .flex()
                        .size(px(18.))
                        .items_center()
                        .justify_center()
                        .rounded(px(4.))
                        .when(can_right, |d| {
                            d.cursor_pointer()
                                .hover(move |s| s.bg(pill_hover))
                                .on_click(cx.listener(move |this, _: &ClickEvent, _w, cx| {
                                    if this.dock_layout.move_right(slot) {
                                        cx.notify();
                                    }
                                }))
                        })
                        .when(!can_right, |d| d.opacity(0.30))
                        .child(
                            div()
                                .text_size(px(11.5 * theme.scale))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(theme.foreground)
                                .child("→"),
                        ),
                );

            if slot != PaneSlot::ItemList {
                let toggle_label = if visible { "Hide" } else { "Show" };
                chip = chip.child(
                    div()
                        .id(("layout-vis-toggle", idx))
                        .flex()
                        .h(px(18.))
                        .items_center()
                        .rounded(px(4.))
                        .bg(if visible {
                            with_alpha(theme.muted, 0.85)
                        } else {
                            with_alpha(theme.primary, 0.14)
                        })
                        .px(px(5.))
                        .cursor_pointer()
                        .hover(move |s| s.bg(pill_hover))
                        .on_click(cx.listener(move |this, _: &ClickEvent, _w, cx| {
                            this.state.update(cx, |s, cx| {
                                match slot {
                                    PaneSlot::Sidebar => s.left_open = !s.left_open,
                                    PaneSlot::Inspector => s.right_open = !s.right_open,
                                    PaneSlot::ItemList => {}
                                }
                                s.save_prefs_now();
                                cx.notify();
                            });
                        }))
                        .child(
                            div()
                                .text_size(px(10.5 * theme.scale))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(if visible {
                                    theme.muted_foreground
                                } else {
                                    theme.primary_deep
                                })
                                .whitespace_nowrap()
                                .child(toggle_label),
                        ),
                );
            }

            panes_row = panes_row.child(chip);
        }

        let reset_hover = with_alpha(theme.foreground, 0.08);
        let done_hover = with_alpha(theme.primary, 0.88);

        div()
            .flex()
            .flex_none()
            .w_full()
            .px(px(12.))
            .pt(px(10.))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .w_full()
                    .gap(px(8.))
                    .rounded(px(10.))
                    .border_1()
                    .border_color(with_alpha(theme.primary, 0.28))
                    .bg(bar_bg)
                    .px(px(12.))
                    .py(px(8.))
                    .shadow(theme.sm_shadow())
                    // Row 1: Title + Presets + Reset / Done
                    .child(
                        div()
                            .flex()
                            .flex_wrap()
                            .w_full()
                            .items_center()
                            .justify_between()
                            .gap(px(8.))
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap(px(8.))
                                    .child(icon("layout-dashboard", 15., theme.primary_deep))
                                    .child(
                                        div()
                                            .text_size(px(12.5 * theme.scale))
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_color(theme.primary_deep)
                                            .whitespace_nowrap()
                                            .child("Customize Layout"),
                                    )
                                    .child(presets_row),
                            )
                            .child(
                                div()
                                    .flex()
                                    .flex_none()
                                    .items_center()
                                    .gap(px(6.))
                                    .child(
                                        div()
                                            .id("layout-reset-btn")
                                            .flex()
                                            .h(px(26.))
                                            .items_center()
                                            .rounded(px(6.))
                                            .border_1()
                                            .border_color(theme.border)
                                            .bg(theme.card)
                                            .px(px(10.))
                                            .cursor_pointer()
                                            .hover(move |s| s.bg(reset_hover))
                                            .on_click(cx.listener(
                                                |this, _: &ClickEvent, _w, cx| {
                                                    let eff = this.dock_layout.reset();
                                                    this.apply_preset_effect(eff, cx);
                                                },
                                            ))
                                            .child(
                                                div()
                                                    .text_size(px(11.5 * theme.scale))
                                                    .font_weight(FontWeight::MEDIUM)
                                                    .text_color(theme.foreground)
                                                    .whitespace_nowrap()
                                                    .child("Reset Layout"),
                                            ),
                                    )
                                    .child(
                                        div()
                                            .id("layout-done-btn")
                                            .flex()
                                            .h(px(26.))
                                            .items_center()
                                            .rounded(px(6.))
                                            .bg(theme.primary)
                                            .px(px(12.))
                                            .cursor_pointer()
                                            .hover(move |s| s.bg(done_hover))
                                            .on_click(cx.listener(
                                                |this, _: &ClickEvent, _w, cx| {
                                                    this.dock_layout.edit_mode = false;
                                                    cx.notify();
                                                },
                                            ))
                                            .child(
                                                div()
                                                    .text_size(px(11.5 * theme.scale))
                                                    .font_weight(FontWeight::SEMIBOLD)
                                                    .text_color(theme.primary_foreground)
                                                    .whitespace_nowrap()
                                                    .child("Done"),
                                            ),
                                    ),
                            ),
                    )
                    // Row 2: Per-pane order & visibility chips
                    .child(
                        div()
                            .flex()
                            .w_full()
                            .items_center()
                            .gap(px(8.))
                            .child(
                                div()
                                    .text_size(px(11. * theme.scale))
                                    .text_color(theme.muted_foreground)
                                    .whitespace_nowrap()
                                    .child("Pane order:"),
                            )
                            .child(panes_row),
                    ),
            )
    }

    fn render_status_bar(
        &self,
        total_items: i64,
        selected_count: usize,
        connector_running: bool,
        connector_port: u16,
        sync_status: &SyncState,
        theme: &ThemeTokens,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let hover_bg = with_alpha(theme.foreground, 0.06);
        let edit_mode = self.dock_layout.edit_mode;

        let count_text = {
            let item_word = if total_items == 1 { "item" } else { "items" };
            if selected_count > 0 {
                format!(
                    "{} {item_word} · {} selected",
                    format_number(total_items),
                    format_number(selected_count as i64)
                )
            } else {
                format!("{} {item_word}", format_number(total_items))
            }
        };

        let (sync_label, sync_color) = match sync_status {
            SyncState::Idle => ("Sync ready".to_owned(), theme.muted_foreground),
            SyncState::Syncing => ("Syncing…".to_owned(), theme.primary),
            SyncState::Synced(msg) => (
                if msg.is_empty() {
                    "Synced".to_owned()
                } else {
                    msg.clone()
                },
                theme.success,
            ),
            SyncState::Error(_) => ("Sync error".to_owned(), theme.destructive),
        };

        let conn_dot_color = if connector_running {
            theme.success
        } else {
            with_alpha(theme.muted_foreground, 0.45)
        };
        let conn_label = format!("127.0.0.1:{connector_port}");

        div()
            .flex()
            .flex_none()
            .h(px(24.))
            .w_full()
            .items_center()
            .justify_between()
            .border_t_1()
            .border_color(theme.border_soft)
            .bg(with_alpha(theme.muted, 0.45))
            .px(px(12.))
            .gap(px(10.))
            // Left: item count & selection summary
            .child(
                div()
                    .text_size(px(11. * theme.scale))
                    .text_color(theme.muted_foreground)
                    .whitespace_nowrap()
                    .child(count_text),
            )
            // Right: Connector/MCP status, Sync state, Customize Layout, Shortcut Help (?)
            .child(
                div()
                    .flex()
                    .flex_none()
                    .items_center()
                    .gap(px(6.))
                    // Local Connector / MCP pill
                    .child(
                        div()
                            .id("status-connector-pill")
                            .flex()
                            .h(px(18.))
                            .items_center()
                            .gap(px(5.))
                            .rounded_full()
                            .px(px(7.))
                            .cursor_pointer()
                            .hover(move |s| s.bg(hover_bg))
                            .on_click(cx.listener(|this, _: &ClickEvent, _w, cx| {
                                this.state.update(cx, |s, cx| {
                                    s.open_dialog = Some(ActiveDialog::DiagnosticReport);
                                    cx.notify();
                                });
                            }))
                            .child(
                                div()
                                    .size(px(6.))
                                    .rounded_full()
                                    .bg(conn_dot_color),
                            )
                            .child(
                                div()
                                    .font_family(theme.font_mono.clone())
                                    .text_size(px(10.5 * theme.scale))
                                    .text_color(theme.muted_foreground)
                                    .whitespace_nowrap()
                                    .child(conn_label),
                            ),
                    )
                    // Sync status pill (click opens SyncStatus dialog)
                    .child(
                        div()
                            .id("status-sync-pill")
                            .flex()
                            .h(px(18.))
                            .items_center()
                            .gap(px(4.))
                            .rounded_full()
                            .px(px(7.))
                            .cursor_pointer()
                            .hover(move |s| s.bg(hover_bg))
                            .on_click(cx.listener(|this, _: &ClickEvent, _w, cx| {
                                this.state.update(cx, |s, cx| {
                                    s.open_dialog = Some(ActiveDialog::SyncStatus);
                                    cx.notify();
                                });
                            }))
                            .child(icon("refresh-cw", 11., sync_color))
                            .child(
                                div()
                                    .text_size(px(11. * theme.scale))
                                    .text_color(sync_color)
                                    .whitespace_nowrap()
                                    .child(sync_label),
                            ),
                    )
                    // Customize Layout toggle button
                    .child(
                        div()
                            .id("status-customize-layout")
                            .flex()
                            .h(px(18.))
                            .items_center()
                            .gap(px(4.))
                            .rounded(px(4.))
                            .px(px(6.))
                            .cursor_pointer()
                            .when(edit_mode, |d| {
                                d.bg(with_alpha(theme.primary, 0.14))
                            })
                            .when(!edit_mode, |d| d.hover(move |s| s.bg(hover_bg)))
                            .on_click(cx.listener(|this, _: &ClickEvent, _w, cx| {
                                this.toggle_layout_edit(cx);
                            }))
                            .child(icon(
                                "layout-dashboard",
                                11.,
                                if edit_mode {
                                    theme.primary_deep
                                } else {
                                    theme.muted_foreground
                                },
                            ))
                            .child(
                                div()
                                    .text_size(px(11. * theme.scale))
                                    .font_weight(if edit_mode {
                                        FontWeight::SEMIBOLD
                                    } else {
                                        FontWeight::NORMAL
                                    })
                                    .text_color(if edit_mode {
                                        theme.primary_deep
                                    } else {
                                        theme.muted_foreground
                                    })
                                    .whitespace_nowrap()
                                    .child("Customize Layout"),
                            ),
                    )
                    // Shortcut Help ("?") button
                    .child(
                        div()
                            .id("status-shortcut-help")
                            .flex()
                            .size(px(18.))
                            .items_center()
                            .justify_center()
                            .rounded_full()
                            .border_1()
                            .border_color(theme.border)
                            .cursor_pointer()
                            .hover(move |s| s.bg(hover_bg))
                            .on_click(cx.listener(|this, _: &ClickEvent, _w, cx| {
                                this.state.update(cx, |s, cx| {
                                    s.open_dialog = Some(ActiveDialog::ShortcutHelp);
                                    cx.notify();
                                });
                            }))
                            .child(
                                div()
                                    .text_size(px(10.5 * theme.scale))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(theme.muted_foreground)
                                    .child("?"),
                            ),
                    ),
            )
    }

    fn render_inner(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let theme = cx.global::<ThemeTokens>().clone();
        let (
            active_tab,
            left_open,
            right_open,
            sidebar_w,
            itempane_w,
            total_items,
            selected_count,
            connector_running,
            connector_port,
            sync_status,
        ) = {
            let st = self.state.read(cx);
            (
                st.active_tab.clone(),
                st.left_open,
                st.right_open,
                st.sidebar_width,
                st.itempane_width,
                st.total_items,
                st.selected_keys.len(),
                st.service_status.connector_running,
                st.service_status.connector_port,
                st.sync_status.clone(),
            )
        };

        let is_library = active_tab == ActiveTab::Library;
        let is_settings = active_tab == ActiveTab::Settings;
        let active_reader = match &active_tab {
            ActiveTab::Reader(id) => self.reader_views.get(id).cloned(),
            _ => None,
        };

        let handle_hover = with_alpha(theme.primary, 0.55);
        let edit_mode = self.dock_layout.edit_mode;

        let visible_slots: Vec<PaneSlot> = self
            .dock_layout
            .order
            .iter()
            .copied()
            .filter(|slot| match slot {
                PaneSlot::Sidebar => left_open,
                PaneSlot::ItemList => true,
                PaneSlot::Inspector => right_open,
            })
            .collect();

        let first_is_sidebar = visible_slots.first() == Some(&PaneSlot::Sidebar);
        let last_is_sidebar = visible_slots.last() == Some(&PaneSlot::Sidebar);

        let mut library_row = div()
            .flex()
            .flex_row()
            .flex_1()
            .min_h_0()
            .w_full()
            .pt(px(12.))
            .pb(px(12.))
            .pl(px(if first_is_sidebar { 0. } else { 12. }))
            .pr(px(if last_is_sidebar { 0. } else { 12. }));

        for (v_idx, &slot) in visible_slots.iter().enumerate() {
            if v_idx > 0 {
                let prev = visible_slots[v_idx - 1];
                let (target, sign) = match (prev, slot) {
                    (PaneSlot::Sidebar, _) => (DragTarget::Sidebar, 1.0),
                    (_, PaneSlot::Sidebar) => (DragTarget::Sidebar, -1.0),
                    (PaneSlot::Inspector, _) => (DragTarget::Inspector, 1.0),
                    (_, PaneSlot::Inspector) => (DragTarget::Inspector, -1.0),
                    (PaneSlot::ItemList, PaneSlot::ItemList) => (DragTarget::Sidebar, 1.0),
                };
                library_row = library_row.child(
                    div()
                        .id(("split-handle", v_idx))
                        .flex()
                        .flex_none()
                        .w(px(12.))
                        .h_full()
                        .items_center()
                        .justify_center()
                        .cursor(CursorStyle::ResizeLeftRight)
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |this, ev: &MouseDownEvent, _w, cx| {
                                this.start_split_drag(target, sign, ev, cx);
                            }),
                        )
                        .child(
                            div()
                                .w(px(2.))
                                .h(px(36.))
                                .rounded_full()
                                .hover(move |s| s.bg(handle_hover)),
                        ),
                );
            }

            let edit_outline = with_alpha(theme.primary, 0.35);
            let pane_el = match slot {
                PaneSlot::Sidebar => div()
                    .flex()
                    .flex_none()
                    .h_full()
                    .w(px(sidebar_w))
                    .min_w(px(170.))
                    .when(edit_mode, |d| {
                        d.rounded(px(10.))
                            .border_1()
                            .border_color(edit_outline)
                    })
                    .child(self.sidebar.clone())
                    .into_any_element(),
                PaneSlot::ItemList => div()
                    .flex()
                    .flex_1()
                    .min_w(px(320.))
                    .min_h_0()
                    .h_full()
                    .when(edit_mode, |d| {
                        d.rounded(px(14.))
                            .border_1()
                            .border_color(edit_outline)
                    })
                    .child(self.items_pane.clone())
                    .into_any_element(),
                PaneSlot::Inspector => div()
                    .flex()
                    .flex_none()
                    .h_full()
                    .w(px(itempane_w))
                    .min_w(px(260.))
                    .when(edit_mode, |d| {
                        d.rounded(px(14.))
                            .border_1()
                            .border_color(edit_outline)
                    })
                    .child(self.item_pane.clone())
                    .into_any_element(),
            };
            library_row = library_row.child(pane_el);
        }

        let edit_bar = if is_library && edit_mode {
            Some(self.render_layout_edit_bar(left_open, right_open, itempane_w, &theme, cx))
        } else {
            None
        };

        let status_bar = self.render_status_bar(
            total_items,
            selected_count,
            connector_running,
            connector_port,
            &sync_status,
            &theme,
            cx,
        );

        div()
            .id("zinc-root")
            .relative()
            .flex()
            .flex_col()
            .size_full()
            .bg(theme.canvas)
            .font_family(theme.font_sans.clone())
            .text_size(px(13. * theme.scale))
            .text_color(theme.foreground)
            .track_focus(&self.focus_handle)
            .on_action(cx.listener(Self::on_open_settings))
            .on_action(cx.listener(Self::on_toggle_sidebar))
            .on_action(cx.listener(Self::on_toggle_item_pane))
            .on_action(cx.listener(Self::on_toggle_menubar))
            .on_action(cx.listener(Self::on_toggle_layout_edit))
            .on_action(cx.listener(Self::on_open_shortcut_help))
            .on_action(cx.listener(Self::on_sync_now))
            .on_action(cx.listener(Self::on_open_sync_status))
            .on_action(cx.listener(Self::on_dismiss_overlay))
            .on_mouse_move(cx.listener(Self::on_drag_move))
            .on_mouse_up(MouseButton::Left, cx.listener(Self::on_drag_end))
            .on_mouse_up_out(MouseButton::Left, cx.listener(Self::on_drag_end))
            // Top bar (menubar + tab strip)
            .child(self.top_bar.clone())
            // Floating Customize Layout toolbar when edit_mode is active
            .when_some(edit_bar, |root, bar| root.child(bar))
            // Library 3-column canvas rendered dynamically in dock_layout.order
            .when(is_library, |root| root.child(library_row))
            // Active PDF Reader tab
            .when_some(active_reader, |root, rv| {
                root.child(
                    div()
                        .flex()
                        .flex_col()
                        .flex_1()
                        .min_h_0()
                        .w_full()
                        .bg(theme.canvas)
                        .child(rv),
                )
            })
            // Settings tab
            .when(is_settings, |root| {
                root.child(
                    div()
                        .flex()
                        .flex_col()
                        .flex_1()
                        .min_h_0()
                        .w_full()
                        .bg(theme.background)
                        .child(self.settings_view.clone()),
                )
            })
            // Bottom 24px Quiet Paper Status & Activity Bar
            .child(status_bar)
            // Full-window transparent overlay layer when dragging a column splitter
            .when(self.drag_split.is_some(), |root| {
                root.child(
                    div()
                        .absolute()
                        .inset_0()
                        .bg(rgba(0x00000001))
                        .cursor(CursorStyle::ResizeLeftRight),
                )
            })
            // Global overlays: popup menus, modal dialogs, toasts
            .child(self.overlay_host.clone())
    }
}

impl Focusable for ZincApp {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Render for ZincApp {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        hot_call(|| self.render_inner(window, cx))
    }
}
