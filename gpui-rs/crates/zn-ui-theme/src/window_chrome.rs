//! The window frame Zinc draws itself when the desktop does not draw one.
//!
//! Every Zinc window asks the desktop to draw its title bar and border
//! (`WindowDecorations::Server`). Windows, macOS, X11 window managers and KDE Plasma do. GNOME on
//! Wayland (Ubuntu's default desktop) draws them only for GTK apps, so GPUI falls back to
//! client-side decorations: without these helpers such a window has no title bar to drag, no
//! minimise, maximise or close buttons, and no edges to resize it from.
//!
//! Each helper checks [`Window::window_decorations`] and adds nothing when the desktop draws the
//! frame, so the other platforms keep their native title bars.

use std::cell::Cell;
use std::rc::Rc;

use gpui::{
    AnyElement, CursorStyle, Decorations, Div, ElementId, InteractiveElement, IntoElement,
    MouseButton, MouseDownEvent, MouseMoveEvent, ParentElement, ResizeEdge, Stateful,
    StatefulInteractiveElement, Styled, Tiling, Window, WindowControlArea, actions, div, px, rgb,
    white,
};

use crate::{ThemeTokens, WhenExt, icon, with_alpha};

actions!(
    zn_window,
    [
        /// Close the window as the desktop's close button would: the window's should-close
        /// checks run first (and may keep it open, for example to hide Zinc in the tray). The
        /// window's root element handles it; [`window_control_buttons`] dispatches it.
        CloseWindow,
    ]
);

/// Width of the strip along each free window edge that resizes the window when dragged.
pub const RESIZE_EDGE_PX: f32 = 5.;
/// Side of the square in each free corner that resizes the window in both directions.
pub const RESIZE_CORNER_PX: f32 = 10.;
/// Leading horizontal inset reserved for macOS traffic-light window buttons when not fullscreen.
pub const MACOS_TRAFFIC_LIGHTS_INSET_PX: f32 = 74.0;
/// Horizontal origin passed to macOS `TitlebarOptions::traffic_light_position`.
pub const MACOS_TRAFFIC_LIGHT_X_PX: f32 = 14.0;
/// Vertical origin for macOS traffic lights inside the 40 px main top bar (`(40 - 12) / 2 = 14`).
pub const MACOS_TRAFFIC_LIGHT_Y_PX: f32 = 14.0;
/// Vertical origin for macOS traffic lights inside the 28 px in-window menubar (`(28 - 12) / 2 = 8`).
pub const MACOS_TRAFFIC_LIGHT_MENUBAR_Y_PX: f32 = 8.0;

/// Vertical origin for macOS traffic lights so the 12 px native buttons stay vertically centered
/// in whichever top row is topmost (`28 px` menubar when shown, `40 px` main bar otherwise).
pub const fn macos_traffic_light_y(show_menubar: bool) -> f32 {
    if show_menubar {
        MACOS_TRAFFIC_LIGHT_MENUBAR_Y_PX
    } else {
        MACOS_TRAFFIC_LIGHT_Y_PX
    }
}
/// Standard width of a Windows 10/11 caption button (Minimize / Maximize / Close).
pub const WIN_CAPTION_BTN_W_PX: f32 = 46.0;
/// Narrow width of a Windows caption button for compact window layouts.
pub const WIN_CAPTION_BTN_NARROW_W_PX: f32 = 36.0;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TopChromePlatform {
    /// Native OS title bar is drawn by the desktop; TopBarView adds no window buttons or traffic-light spacer.
    NativeServer,
    /// Windows custom DWM title bar (`TitlebarOptions::appears_transparent = true`):
    /// flush right-hand caption buttons (`WindowControlArea::{Min, Max, Close}`) + `WindowControlArea::Drag`.
    Windows,
    /// macOS transparent full-size content view (`appears_transparent = true` + `traffic_light_position`):
    /// left traffic-light inset (when not fullscreen) + drag area; AppKit draws the real traffic lights.
    MacOs,
    /// Linux Wayland & X11 client-side decorations (`Decorations::Client { tiling }`):
    /// right-hand themed Minimize / Maximize / Close buttons + `window_drag_area` + `window_frame` resize zones.
    LinuxClient,
}

pub fn resolve_top_chrome_for(
    target_os: &str,
    has_client_decorations: bool,
    active_custom_titlebar: bool,
) -> TopChromePlatform {
    if has_client_decorations {
        return TopChromePlatform::LinuxClient;
    }
    if !active_custom_titlebar {
        return TopChromePlatform::NativeServer;
    }
    match target_os {
        "windows" => TopChromePlatform::Windows,
        "macos" => TopChromePlatform::MacOs,
        // On Linux, actual client-side mode is reflected in `window.window_decorations()`
        // (`has_client_decorations`). If X11 fell back to `Decorations::Server` (e.g. no compositor),
        // we must not draw a duplicate title bar.
        _ => TopChromePlatform::NativeServer,
    }
}

pub fn resolve_top_chrome(
    window: &Window,
    active_custom_titlebar: bool,
    platform_override: Option<TopChromePlatform>,
) -> TopChromePlatform {
    if let Some(ov) = platform_override {
        return ov;
    }
    resolve_top_chrome_for(
        std::env::consts::OS,
        client_decorations(window).is_some(),
        active_custom_titlebar,
    )
}

/// The window's tiling when Zinc has to draw the window frame itself, or `None` when the desktop
/// draws it. A maximised or full-screen window is tiled on every side.
pub fn client_decorations(window: &Window) -> Option<Tiling> {
    match window.window_decorations() {
        Decorations::Client { tiling } => Some(tiling),
        Decorations::Server => None,
    }
}

/// The edges and corners that resize a window with this tiling. An edge against the screen or
/// another tiled window does not resize, and a corner needs both of its edges free.
pub fn resize_edges(tiling: Tiling) -> Vec<ResizeEdge> {
    let (top, bottom, left, right) = (!tiling.top, !tiling.bottom, !tiling.left, !tiling.right);
    [
        (top, ResizeEdge::Top),
        (bottom, ResizeEdge::Bottom),
        (left, ResizeEdge::Left),
        (right, ResizeEdge::Right),
        // Corners come after the edges so they are drawn above them and win where they overlap.
        (top && left, ResizeEdge::TopLeft),
        (top && right, ResizeEdge::TopRight),
        (bottom && left, ResizeEdge::BottomLeft),
        (bottom && right, ResizeEdge::BottomRight),
    ]
    .into_iter()
    .filter_map(|(free, edge)| free.then_some(edge))
    .collect()
}

fn resize_cursor(edge: ResizeEdge) -> CursorStyle {
    match edge {
        ResizeEdge::Top | ResizeEdge::Bottom => CursorStyle::ResizeUpDown,
        ResizeEdge::Left | ResizeEdge::Right => CursorStyle::ResizeLeftRight,
        ResizeEdge::TopLeft | ResizeEdge::BottomRight => CursorStyle::ResizeUpLeftDownRight,
        ResizeEdge::TopRight | ResizeEdge::BottomLeft => CursorStyle::ResizeUpRightDownLeft,
    }
}

/// A strip along `edge`, inside the window, that starts a desktop resize when pressed. It takes
/// clicks from the content below it, but lets scrolling through.
fn resize_zone(edge: ResizeEdge) -> Stateful<Div> {
    let side = px(RESIZE_EDGE_PX);
    let corner = px(RESIZE_CORNER_PX);
    let zone = div()
        .id(ElementId::Name(format!("window-resize-{edge:?}").into()))
        .absolute()
        .block_mouse_except_scroll();
    let zone = match edge {
        ResizeEdge::Top => zone.top_0().left_0().right_0().h(side),
        ResizeEdge::Bottom => zone.bottom_0().left_0().right_0().h(side),
        ResizeEdge::Left => zone.left_0().top_0().bottom_0().w(side),
        ResizeEdge::Right => zone.right_0().top_0().bottom_0().w(side),
        ResizeEdge::TopLeft => zone.top_0().left_0().size(corner),
        ResizeEdge::TopRight => zone.top_0().right_0().size(corner),
        ResizeEdge::BottomLeft => zone.bottom_0().left_0().size(corner),
        ResizeEdge::BottomRight => zone.bottom_0().right_0().size(corner),
    };
    zone.cursor(resize_cursor(edge))
        .on_mouse_down(MouseButton::Left, move |_, window, cx| {
            cx.stop_propagation();
            window.start_window_resize(edge);
        })
}

/// Wrap a window's whole content in the frame Zinc draws when the desktop does not: a hairline
/// `border` on each free edge and strips along them that resize the window. The content keeps the
/// window's full size and origin, so positions taken from mouse events still line up with it.
/// When the desktop draws the frame, the content is returned unchanged.
pub fn window_frame(
    content: impl IntoElement,
    border: bool,
    window: &Window,
    theme: &ThemeTokens,
) -> AnyElement {
    let Some(tiling) = client_decorations(window) else {
        return content.into_any_element();
    };
    let outline = div()
        .absolute()
        .inset_0()
        .border_color(theme.border)
        .when(!tiling.top, |d| d.border_t_1())
        .when(!tiling.bottom, |d| d.border_b_1())
        .when(!tiling.left, |d| d.border_l_1())
        .when(!tiling.right, |d| d.border_r_1());
    let mut frame = div()
        .relative()
        .flex()
        .flex_col()
        .size_full()
        .child(content);
    if border {
        frame = frame.child(outline);
    }
    frame
        .children(resize_edges(tiling).into_iter().map(resize_zone))
        .into_any_element()
}

/// Remembers, between mouse events, that the left button went down on a window drag area. The
/// window starts moving with the pointer's first movement after that, so a click or double-click
/// on the area stays a click. Keep one per window, in its root view.
#[derive(Clone, Default)]
pub struct WindowDragState(Rc<Cell<bool>>);

/// Empty space that acts like a title bar when Zinc draws the window frame: dragging it moves the
/// window, double-clicking maximises or restores it, and right-clicking opens the desktop's window
/// menu. Give it a size, and keep it clear of buttons and other controls.
pub fn window_drag_area(id: impl Into<ElementId>, drag: &WindowDragState) -> Stateful<Div> {
    let on_down = drag.0.clone();
    let on_move = drag.0.clone();
    let on_up = drag.0.clone();
    div()
        .id(id)
        .window_control_area(WindowControlArea::Drag)
        .on_mouse_down(MouseButton::Left, move |ev: &MouseDownEvent, window, _| {
            let client_handled = !cfg!(target_os = "windows") || client_decorations(window).is_some();
            if !client_handled {
                on_down.set(false);
                return;
            }
            let double_click = ev.click_count >= 2;
            on_down.set(!double_click);
            if double_click {
                #[cfg(target_os = "macos")]
                {
                    window.titlebar_double_click();
                }
                #[cfg(not(target_os = "macos"))]
                {
                    window.zoom_window();
                }
            }
        })
        .on_mouse_move(move |ev: &MouseMoveEvent, window, _| {
            let client_handled = !cfg!(target_os = "windows") || client_decorations(window).is_some();
            if !client_handled {
                on_move.set(false);
                return;
            }
            if on_move.replace(false) && ev.pressed_button == Some(MouseButton::Left) {
                window.start_window_move();
            }
        })
        .on_mouse_up(MouseButton::Left, move |_, _, _| on_up.set(false))
        .on_mouse_down(MouseButton::Right, |ev: &MouseDownEvent, window, _| {
            let client_handled = !cfg!(target_os = "windows") || client_decorations(window).is_some();
            if client_handled && window.window_controls().window_menu {
                window.show_window_menu(ev.position);
            }
        })
}

fn control_button(id: &'static str, icon_name: &str, theme: &ThemeTokens) -> Stateful<Div> {
    let rest = with_alpha(theme.foreground, 0.07);
    let hover = with_alpha(theme.foreground, 0.13);
    let pressed = with_alpha(theme.foreground, 0.2);
    div()
        .id(id)
        .debug_selector(move || id.into())
        .flex()
        .flex_none()
        .size(px(24.))
        .items_center()
        .justify_center()
        .rounded_full()
        .bg(rest)
        .hover(move |s| s.bg(hover))
        .active(move |s| s.bg(pressed))
        .child(icon(icon_name, 14., theme.foreground))
}

/// Minimise, maximise (or restore) and close buttons for a window whose frame Zinc draws, as
/// GNOME places them at the right end of a title bar. Buttons the desktop does not offer are left
/// out; close is always there. Close dispatches [`CloseWindow`], which the window's root element
/// must handle.
pub fn window_control_buttons(window: &Window, theme: &ThemeTokens) -> Div {
    let controls = window.window_controls();
    let maximize_icon = if window.is_maximized() {
        "copy"
    } else {
        "square"
    };
    div()
        .flex()
        .flex_none()
        .items_center()
        .gap(px(10.))
        .pl(px(8.))
        .when(controls.minimize, |d| {
            d.child(
                control_button("window-minimize", "minus", theme).on_click(|_, window, cx| {
                    cx.stop_propagation();
                    window.minimize_window();
                }),
            )
        })
        .when(controls.maximize, |d| {
            d.child(
                control_button("window-maximize", maximize_icon, theme).on_click(
                    |_, window, cx| {
                        cx.stop_propagation();
                        window.zoom_window();
                    },
                ),
            )
        })
        .child(
            control_button("window-close", "x", theme).on_click(|_, window, cx| {
                cx.stop_propagation();
                window.dispatch_action(Box::new(CloseWindow), cx);
            }),
        )
}

/// Windows 10/11 flush right-hand caption buttons (Minimize / Maximize or Restore / Close) for a
/// custom DWM title bar. Each button tags its native [`WindowControlArea`] so `WM_NCHITTEST`
/// reports `HTMINBUTTON`, `HTMAXBUTTON` (enabling Windows 11 Snap Layouts), and `HTCLOSE`.
/// Click handlers call `cx.stop_propagation()` so `WM_NCLBUTTONUP` does not double-fire.
pub fn windows_caption_buttons(
    window: &Window,
    row_height: f32,
    narrow: bool,
    theme: &ThemeTokens,
) -> Div {
    let controls = window.window_controls();
    let btn_w = if narrow {
        WIN_CAPTION_BTN_NARROW_W_PX
    } else {
        WIN_CAPTION_BTN_W_PX
    };
    let maximize_icon = if window.is_maximized() {
        "copy"
    } else {
        "square"
    };
    let hover_bg = with_alpha(theme.foreground, if theme.dark { 0.09 } else { 0.07 });
    let active_bg = with_alpha(theme.foreground, if theme.dark { 0.15 } else { 0.12 });
    div()
        .flex()
        .flex_none()
        .items_center()
        .h(px(row_height))
        .when(controls.minimize, |d| {
            d.child(
                div()
                    .id("window-minimize")
                    .debug_selector(|| "window-minimize".into())
                    .window_control_area(WindowControlArea::Min)
                    .flex()
                    .flex_none()
                    .w(px(btn_w))
                    .h(px(row_height))
                    .items_center()
                    .justify_center()
                    .hover(move |s| s.bg(hover_bg))
                    .active(move |s| s.bg(active_bg))
                    .child(icon("minus", 14., theme.foreground))
                    .on_click(|_, window, cx| {
                        cx.stop_propagation();
                        window.minimize_window();
                    }),
            )
        })
        .when(controls.maximize, |d| {
            d.child(
                div()
                    .id("window-maximize")
                    .debug_selector(|| "window-maximize".into())
                    .window_control_area(WindowControlArea::Max)
                    .flex()
                    .flex_none()
                    .w(px(btn_w))
                    .h(px(row_height))
                    .items_center()
                    .justify_center()
                    .hover(move |s| s.bg(hover_bg))
                    .active(move |s| s.bg(active_bg))
                    .child(icon(maximize_icon, 13., theme.foreground))
                    .on_click(|_, window, cx| {
                        cx.stop_propagation();
                        window.zoom_window();
                    }),
            )
        })
        .child(
            div()
                .id("window-close")
                .debug_selector(|| "window-close".into())
                .window_control_area(WindowControlArea::Close)
                .group("win-caption-close")
                .relative()
                .flex()
                .flex_none()
                .w(px(btn_w))
                .h(px(row_height))
                .items_center()
                .justify_center()
                .hover(|s| s.bg(rgb(0xc42b1c)))
                .active(|s| s.bg(rgb(0xb12618)))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .justify_center()
                        .group_hover("win-caption-close", |s| s.opacity(0.0))
                        .child(icon("x", 15., theme.foreground)),
                )
                .child(
                    div()
                        .absolute()
                        .inset_0()
                        .flex()
                        .items_center()
                        .justify_center()
                        .opacity(0.0)
                        .group_hover("win-caption-close", |s| s.opacity(1.0))
                        .child(icon("x", 15., white())),
                )
                .on_click(|_, window, cx| {
                    cx.stop_propagation();
                    window.dispatch_action(Box::new(CloseWindow), cx);
                }),
        )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn floating_window_resizes_from_every_edge_and_corner() {
        let edges = resize_edges(Tiling::default());
        assert_eq!(edges.len(), 8);
        // Corners are drawn last, above the edges they overlap.
        assert_eq!(
            &edges[4..],
            &[
                ResizeEdge::TopLeft,
                ResizeEdge::TopRight,
                ResizeEdge::BottomLeft,
                ResizeEdge::BottomRight,
            ]
        );
    }

    #[test]
    fn maximised_window_has_no_resize_edges() {
        assert!(resize_edges(Tiling::tiled()).is_empty());
    }

    #[test]
    fn window_tiled_to_the_left_resizes_only_from_its_right_edge() {
        let tiling = Tiling {
            top: true,
            left: true,
            bottom: true,
            right: false,
        };
        assert_eq!(resize_edges(tiling), vec![ResizeEdge::Right]);
    }

    #[test]
    fn resolve_top_chrome_for_windows() {
        assert_eq!(
            resolve_top_chrome_for("windows", false, true),
            TopChromePlatform::Windows
        );
        assert_eq!(
            resolve_top_chrome_for("windows", false, false),
            TopChromePlatform::NativeServer
        );
    }

    #[test]
    fn resolve_top_chrome_for_macos() {
        assert_eq!(
            resolve_top_chrome_for("macos", false, true),
            TopChromePlatform::MacOs
        );
        assert_eq!(
            resolve_top_chrome_for("macos", false, false),
            TopChromePlatform::NativeServer
        );
    }

    #[test]
    fn resolve_top_chrome_for_linux_and_fallback() {
        assert_eq!(
            resolve_top_chrome_for("linux", true, true),
            TopChromePlatform::LinuxClient
        );
        assert_eq!(
            resolve_top_chrome_for("linux", true, false),
            TopChromePlatform::LinuxClient
        );
        assert_eq!(
            resolve_top_chrome_for("linux", false, true),
            TopChromePlatform::NativeServer
        );
    }

    #[test]
    fn resolve_top_chrome_for_unknown_os() {
        assert_eq!(
            resolve_top_chrome_for("unknown", false, true),
            TopChromePlatform::NativeServer
        );
    }

    #[test]
    fn macos_traffic_light_y_centers_in_main_bar_and_menubar() {
        assert_eq!(macos_traffic_light_y(false), 14.0);
        assert_eq!(macos_traffic_light_y(true), 8.0);
    }
}
