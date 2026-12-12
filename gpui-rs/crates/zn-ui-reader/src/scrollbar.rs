//! Scrollbar shared by the PDF canvas and the reflowed article.
use std::rc::Rc;

use gpui::{
    Along, App, Axis, Bounds, DispatchPhase, HitboxBehavior, Hsla, IntoElement, MouseButton,
    MouseDownEvent, MouseMoveEvent, MouseUpEvent, Pixels, Point, ScrollHandle, Styled, Window,
    canvas, fill, px,
};
use zn_ui_theme::with_alpha;

const STRIP: f32 = 14.;
const MIN_THUMB: f32 = 28.;

#[derive(Clone, Copy)]
struct Thumb {
    start: f32,
    length: f32,
    travel: f32,
    max: f32,
}

impl Thumb {
    fn new(viewport: f32, max: f32, offset: f32) -> Option<Self> {
        if max < 1. || viewport <= MIN_THUMB {
            return None;
        }
        let length = (viewport * viewport / (viewport + max)).max(MIN_THUMB);
        let travel = viewport - length;
        Some(Self {
            start: travel * (-offset / max).clamp(0., 1.),
            length,
            travel,
            max,
        })
    }

    // A track click centres the thumb. A thumb press keeps the grabbed point under the mouse.
    fn grab(self, pos: f32) -> f32 {
        let relative = (pos - self.start) / self.length;
        if (0.0..=1.0).contains(&relative) {
            relative
        } else {
            0.5
        }
    }

    fn offset(self, pos: f32, grab: f32) -> f32 {
        -self.max * ((pos - grab * self.length) / self.travel).clamp(0., 1.)
    }
}

/// Scrollbar shared by the PDF canvas and the reflowed article, invoking `on_scroll` whenever a
/// press or drag moves the view.
pub(crate) fn reader_scrollbar_with_on_scroll<F: Fn(&mut Window, &mut App) + 'static>(
    handle: &ScrollHandle,
    axis: Axis,
    ink: Hsla,
    on_scroll: F,
) -> impl IntoElement + use<F> {
    let on_scroll = Rc::new(on_scroll);
    let handle = handle.clone();
    canvas(
        // Prepaint after the scroll container so its bounds and scroll range are current,
        // even on the first frame or when the article reflows.
        move |_, window, _| {
            let bounds = handle.bounds();
            let thumb = Thumb::new(
                bounds.size.along(axis).into(),
                handle.max_offset().along(axis).into(),
                handle.offset().along(axis).into(),
            )?;
            let cross = axis.invert();
            let strip = Bounds::new(
                bounds
                    .origin
                    .apply_along(cross, |v| v + bounds.size.along(cross) - px(STRIP)),
                bounds.size.apply_along(cross, |_| px(STRIP)),
            );
            let hit = window.insert_hitbox(strip, HitboxBehavior::BlockMouseExceptScroll);
            Some((handle, thumb, hit))
        },
        move |_, state, window, cx| {
            let Some((handle, thumb, hit)) = state else {
                return;
            };
            let view = window.current_view();
            let drag =
                window.use_keyed_state(("reader-scrollbar-grab", view), cx, |_, _| None::<f32>);
            let dragging = drag.read(cx).is_some();
            let hovered = hit.is_hovered(window);
            let width = if hovered || dragging { 10. } else { 7. };
            let alpha = if dragging {
                0.78
            } else if hovered {
                0.62
            } else {
                0.46
            };
            let cross = axis.invert();
            let bar = Bounds::new(
                hit.origin
                    .apply_along(axis, |v| v + px(thumb.start))
                    .apply_along(cross, |v| v + px((STRIP - width) / 2.)),
                hit.size
                    .apply_along(axis, |_| px(thumb.length))
                    .apply_along(cross, |_| px(width)),
            );
            window.paint_quad(fill(hit.bounds, with_alpha(ink, 0.06)));
            window.paint_quad(fill(bar, with_alpha(ink, alpha)).corner_radii(px(width / 2.)));

            let origin = hit.origin.along(axis);
            let position = move |p: Point<Pixels>| f32::from(p.along(axis) - origin);
            let scroll = move |pos, grab| {
                handle.set_offset(
                    handle
                        .offset()
                        .apply_along(axis, |_| px(thumb.offset(pos, grab))),
                );
            };
            let press = drag.clone();
            let down_hit = hit.clone();
            let jump = scroll.clone();
            let down_on_scroll = on_scroll.clone();
            window.on_mouse_event(move |ev: &MouseDownEvent, phase, window, cx| {
                if phase == DispatchPhase::Bubble
                    && ev.button == MouseButton::Left
                    && down_hit.is_hovered(window)
                {
                    let pos = position(ev.position);
                    let grab = thumb.grab(pos);
                    press.write(cx, Some(grab));
                    jump(pos, grab);
                    down_on_scroll(window, cx);
                    cx.notify(view);
                    cx.stop_propagation();
                }
            });
            // Capture across the window so drifting off the narrow strip does not lose the drag.
            let moving = drag.clone();
            window.on_mouse_event(move |ev: &MouseMoveEvent, phase, window, cx| {
                if phase != DispatchPhase::Capture {
                    return;
                }
                if let Some(grab) = *moving.read(cx) {
                    if ev.dragging() {
                        scroll(position(ev.position), grab);
                        on_scroll(window, cx);
                        cx.stop_propagation();
                    } else {
                        moving.write(cx, None);
                    }
                    cx.notify(view);
                } else if hovered != hit.is_hovered(window) {
                    window.refresh();
                }
            });
            window.on_mouse_event(move |ev: &MouseUpEvent, phase, _, cx| {
                if phase == DispatchPhase::Capture
                    && ev.button == MouseButton::Left
                    && drag.read(cx).is_some()
                {
                    drag.write(cx, None);
                    cx.notify(view);
                    cx.stop_propagation();
                }
            });
        },
    )
    .absolute()
    .inset_0()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn thumb_fits_the_viewport_and_clamps_at_both_ends() {
        assert!(Thumb::new(600., 0., 0.).is_none());
        assert!(Thumb::new(20., 500., 0.).is_none());
        let thumb = Thumb::new(600., 1800., -900.).unwrap();
        assert_eq!((thumb.start, thumb.length), (225., 150.));
        let grab = thumb.grab(255.);
        assert_eq!(thumb.offset(255., grab), -900.);
        assert_eq!(thumb.offset(-10., grab), 0.);
        assert_eq!(thumb.offset(610., grab), -1800.);
        assert_eq!(thumb.grab(100.), 0.5);
        let long = Thumb::new(600., 100_000., -100_000.).unwrap();
        assert_eq!(long.length, MIN_THUMB);
        assert_eq!(long.start + long.length, 600.);
    }
}
