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
    StatefulInteractiveElement, Styled, Tiling, Window, actions, div, px,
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
        .on_mouse_down(MouseButton::Left, move |ev: &MouseDownEvent, window, _| {
            let double_click = ev.click_count >= 2;
            on_down.set(!double_click);
            if double_click {
                window.zoom_window();
            }
        })
        .on_mouse_move(move |ev: &MouseMoveEvent, window, _| {
            if on_move.replace(false) && ev.pressed_button == Some(MouseButton::Left) {
                window.start_window_move();
            }
        })
        .on_mouse_up(MouseButton::Left, move |_, _, _| on_up.set(false))
        .on_mouse_down(MouseButton::Right, |ev: &MouseDownEvent, window, _| {
            if window.window_controls().window_menu {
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
                control_button("window-minimize", "minus", theme)
                    .on_click(|_, window, _| window.minimize_window()),
            )
        })
        .when(controls.maximize, |d| {
            d.child(
                control_button("window-maximize", maximize_icon, theme)
                    .on_click(|_, window, _| window.zoom_window()),
            )
        })
        .child(
            control_button("window-close", "x", theme).on_click(|_, window, cx| {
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
}
