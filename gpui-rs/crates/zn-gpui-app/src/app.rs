use std::collections::HashMap;

use gpui::{
    App, Context, CursorStyle, Entity, FocusHandle, Focusable, IntoElement, MouseButton,
    MouseDownEvent, MouseMoveEvent, MouseUpEvent, Render, Window, actions, div, prelude::*, px,
    rgba,
};
use zn_ui_chrome::{OverlayHostView, SidebarView, TopBarView};
use zn_ui_itempane::ItemPaneView;
use zn_ui_list::ItemsPaneView;
use zn_ui_reader::ReaderView;
use zn_ui_settings::SettingsView;
use zn_ui_state::{ActiveTab, AppState};
use zn_ui_theme::{ThemeTokens, hot_call, with_alpha};

actions!(
    zinc_app,
    [
        Quit,
        OpenSettings,
        ToggleSidebar,
        ToggleItemPane,
        ToggleMenubar,
        DismissOverlay,
    ]
);

#[derive(Debug, Clone, Copy, PartialEq)]
enum DragSplit {
    Left { start_x: f32, start_w: f32 },
    Right { start_x: f32, start_w: f32 },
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
}

impl ZincApp {
    pub fn new(state: Entity<AppState>, cx: &mut Context<Self>) -> Self {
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

    fn on_dismiss_overlay(&mut self, _: &DismissOverlay, _: &mut Window, cx: &mut Context<Self>) {
        self.state.update(cx, |s, cx| {
            if s.open_menu.take().is_some() || s.open_dialog.take().is_some() {
                cx.notify();
            }
        });
    }

    fn start_left_drag(&mut self, ev: &MouseDownEvent, _: &mut Window, cx: &mut Context<Self>) {
        let start_w = self.state.read(cx).sidebar_width;
        self.drag_split = Some(DragSplit::Left {
            start_x: f32::from(ev.position.x),
            start_w,
        });
        cx.notify();
    }

    fn start_right_drag(&mut self, ev: &MouseDownEvent, _: &mut Window, cx: &mut Context<Self>) {
        let start_w = self.state.read(cx).itempane_width;
        self.drag_split = Some(DragSplit::Right {
            start_x: f32::from(ev.position.x),
            start_w,
        });
        cx.notify();
    }

    fn on_drag_move(&mut self, ev: &MouseMoveEvent, _: &mut Window, cx: &mut Context<Self>) {
        let Some(drag) = self.drag_split else {
            return;
        };
        let cur_x = f32::from(ev.position.x);
        match drag {
            DragSplit::Left { start_x, start_w } => {
                let next = (start_w + (cur_x - start_x)).clamp(170.0, 440.0);
                self.state.update(cx, |s, cx| {
                    s.sidebar_width = next;
                    cx.notify();
                });
            }
            DragSplit::Right { start_x, start_w } => {
                let next = (start_w - (cur_x - start_x)).clamp(260.0, 620.0);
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

    fn render_inner(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let theme = cx.global::<ThemeTokens>().clone();
        let (active_tab, left_open, right_open, sidebar_w, itempane_w) = {
            let st = self.state.read(cx);
            (
                st.active_tab.clone(),
                st.left_open,
                st.right_open,
                st.sidebar_width,
                st.itempane_width,
            )
        };

        let is_library = active_tab == ActiveTab::Library;
        let is_settings = active_tab == ActiveTab::Settings;
        let active_reader = match &active_tab {
            ActiveTab::Reader(id) => self.reader_views.get(id).cloned(),
            _ => None,
        };

        let left_handle_hover = with_alpha(theme.primary, 0.55);
        let right_handle_hover = with_alpha(theme.primary, 0.55);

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
            .on_action(cx.listener(Self::on_dismiss_overlay))
            .on_mouse_move(cx.listener(Self::on_drag_move))
            .on_mouse_up(MouseButton::Left, cx.listener(Self::on_drag_end))
            .on_mouse_up_out(MouseButton::Left, cx.listener(Self::on_drag_end))
            // Top bar (menubar + tab strip)
            .child(self.top_bar.clone())
            // Library 3-column canvas (12px top/right/bottom gutter around raised white cards)
            .when(is_library, |root| {
                root.child(
                    div()
                        .flex()
                        .flex_row()
                        .flex_1()
                        .min_h_0()
                        .w_full()
                        .pt(px(12.))
                        .pr(px(12.))
                        .pb(px(12.))
                        .pl(px(if left_open { 0. } else { 12. }))
                        // Left sidebar + 12px resizable gutter
                        .when(left_open, |row| {
                            row.child(
                                div()
                                    .flex()
                                    .flex_none()
                                    .h_full()
                                    .w(px(sidebar_w))
                                    .min_w(px(170.))
                                    .child(self.sidebar.clone()),
                            )
                            .child(
                                div()
                                    .id("split-left")
                                    .flex()
                                    .flex_none()
                                    .w(px(12.))
                                    .h_full()
                                    .items_center()
                                    .justify_center()
                                    .cursor(CursorStyle::ResizeLeftRight)
                                    .on_mouse_down(MouseButton::Left, cx.listener(Self::start_left_drag))
                                    .child(
                                        div()
                                            .w(px(2.))
                                            .h(px(36.))
                                            .rounded_full()
                                            .hover(move |s| s.bg(left_handle_hover)),
                                    ),
                            )
                        })
                        // Centre items card
                        .child(
                            div()
                                .flex()
                                .flex_1()
                                .min_w(px(320.))
                                .min_h_0()
                                .h_full()
                                .child(self.items_pane.clone()),
                        )
                        // 12px resizable gutter + Right item details card
                        .when(right_open, |row| {
                            row.child(
                                div()
                                    .id("split-right")
                                    .flex()
                                    .flex_none()
                                    .w(px(12.))
                                    .h_full()
                                    .items_center()
                                    .justify_center()
                                    .cursor(CursorStyle::ResizeLeftRight)
                                    .on_mouse_down(MouseButton::Left, cx.listener(Self::start_right_drag))
                                    .child(
                                        div()
                                            .w(px(2.))
                                            .h(px(36.))
                                            .rounded_full()
                                            .hover(move |s| s.bg(right_handle_hover)),
                                    ),
                            )
                            .child(
                                div()
                                    .flex()
                                    .flex_none()
                                    .h_full()
                                    .w(px(itempane_w))
                                    .min_w(px(260.))
                                    .child(self.item_pane.clone()),
                            )
                        }),
                )
            })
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
