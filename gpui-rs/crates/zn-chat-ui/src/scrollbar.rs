//! Visible, draggable, clickable-track scrollbar matching Zinc's own scrollbars.
//!
//! Geometry mirrors `zn-ui-list/src/scrollbar.rs` and colors mirror
//! `zn-ui-theme::scroll_thumb_overlay`:
//! - 14 px hit strip at the right edge;
//! - 4 px thumb at rest (`fg_muted` at 42% alpha), 8 px while hovered/dragged (72% alpha);
//! - minimum 28 px thumb height;
//! - pressing the thumb drags it while keeping the grabbed point;
//! - pressing the empty track jumps so the thumb centers on the pointer, then drags.
//!
//! Works uniformly with both `ScrollHandle` (settings, catalog, approval card,
//! chips, composer) and `ListState` (virtualized variable-height conversation).

use std::cell::Cell;
use std::rc::Rc;

use ely_core::theme::ActiveTheme;
use gpui::{
    App, AppContext as _, Bounds, ElementId, EmptyView, Entity, EntityId, InteractiveElement as _,
    IntoElement, ListState, MouseButton, MouseDownEvent, ParentElement as _, Pixels, ScrollHandle,
    SharedString, StatefulInteractiveElement as _, Styled as _, Window, canvas, div, point,
    prelude::FluentBuilder as _, px,
};

/// Width of the invisible right-edge strip that receives mouse events.
pub const STRIP_W: f32 = 14.0;
/// Thumb width at rest and while hovered or dragged.
pub const THUMB_IDLE_W: f32 = 4.0;
pub const THUMB_ACTIVE_W: f32 = 8.0;
/// Minimum thumb length so it stays easy to grab in long lists.
pub const MIN_THUMB: f32 = 28.0;
/// Top and bottom track inset in pixels.
pub const TRACK_PAD: f32 = 3.0;

/// Scroll backing controlled by [`render_chat_scrollbar`].
#[derive(Clone)]
pub enum ScrollTarget {
    Handle(ScrollHandle),
    List(ListState),
}

impl From<&ScrollHandle> for ScrollTarget {
    fn from(handle: &ScrollHandle) -> Self {
        Self::Handle(handle.clone())
    }
}

impl From<&ListState> for ScrollTarget {
    fn from(list: &ListState) -> Self {
        Self::List(list.clone())
    }
}

impl ScrollTarget {
    /// `(viewport_h, max_offset_y, scroll_y)` in pixels.
    pub fn metrics(&self) -> (f32, f32, f32) {
        match self {
            Self::Handle(handle) => {
                let viewport_h = f32::from(handle.bounds().size.height);
                let max_y = f32::from(handle.max_offset().y).max(0.0);
                let scroll_y = (-f32::from(handle.offset().y)).clamp(0.0, max_y);
                (viewport_h, max_y, scroll_y)
            }
            Self::List(list) => {
                let viewport_h = f32::from(list.viewport_bounds().size.height);
                let max_y = f32::from(list.max_offset_for_scrollbar().y).max(0.0);
                let scroll_y =
                    (-f32::from(list.scroll_px_offset_for_scrollbar().y)).clamp(0.0, max_y);
                (viewport_h, max_y, scroll_y)
            }
        }
    }

    pub fn set_scroll_y(&self, scroll_y: f32) {
        let (_, max_y, _) = self.metrics();
        let clamped = scroll_y.clamp(0.0, max_y);
        match self {
            Self::Handle(handle) => {
                let x = handle.offset().x;
                handle.set_offset(point(x, px(-clamped)));
            }
            Self::List(list) => {
                if max_y > 0.5 && clamped >= max_y - 0.5 {
                    list.scroll_to_end();
                } else {
                    list.set_offset_from_scrollbar(point(px(0.), px(-clamped)));
                }
            }
        }
    }

    pub fn begin_drag(&self) {
        if let Self::List(list) = self {
            list.scrollbar_drag_started();
        }
    }

    pub fn end_drag(&self) {
        if let Self::List(list) = self {
            list.scrollbar_drag_ended();
        }
    }
}

/// Pure thumb geometry in pixels relative to the track top.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Thumb {
    pub top: f32,
    pub len: f32,
    pub travel: f32,
    pub max_offset: f32,
}

/// Computes thumb position and length for `content` px viewed through `viewport` px,
/// scrolled down by `offset` px, in a `track` px tall track.
/// Returns `None` when everything fits without vertical scrolling.
pub fn thumb_geometry(content: f32, viewport: f32, offset: f32, track: f32) -> Option<Thumb> {
    if !(content.is_finite() && viewport.is_finite() && offset.is_finite() && track.is_finite()) {
        return None;
    }
    let content_f64 = f64::from(content);
    let viewport_f64 = f64::from(viewport);
    let offset_f64 = f64::from(offset);
    let track_f64 = f64::from(track);
    if track_f64 <= 0.0 || viewport_f64 <= 0.0 || content_f64 <= viewport_f64 + 0.5 {
        return None;
    }
    let min_thumb = f64::from(MIN_THUMB).min(track_f64);
    let len_f64 = (track_f64 * viewport_f64 / content_f64).clamp(min_thumb, track_f64);
    let travel_f64 = (track_f64 - len_f64).max(0.0);
    let max_offset_f64 = content_f64 - viewport_f64;
    let max_offset = max_offset_f64 as f32;
    let frac = if offset >= max_offset {
        1.0
    } else {
        (offset_f64 / max_offset_f64).clamp(0.0, 1.0)
    };
    Some(Thumb {
        top: (frac * travel_f64) as f32,
        len: len_f64 as f32,
        travel: travel_f64 as f32,
        max_offset,
    })
}

/// Computes the scroll offset (px) that places the thumb top at `thumb_top` px.
pub fn offset_for_thumb_top(thumb: &Thumb, thumb_top: f32) -> f32 {
    if !(thumb_top.is_finite() && thumb.travel.is_finite() && thumb.max_offset.is_finite()) {
        return 0.0;
    }
    let travel = f64::from(thumb.travel);
    if travel <= 0.0 {
        return 0.0;
    }
    let frac = (f64::from(thumb_top) / travel).clamp(0.0, 1.0);
    (frac * f64::from(thumb.max_offset)) as f32
}

/// Computes the scroll offset when clicking on the track at `local_y` px from track top,
/// centering the thumb on the pointer.
pub fn offset_for_track_click(thumb: &Thumb, local_y: f32) -> f32 {
    offset_for_thumb_top(thumb, local_y - thumb.len * 0.5)
}

#[derive(Clone)]
struct ThumbDrag {
    owner: EntityId,
    start_thumb_top: f32,
    anchor_y: Rc<Cell<Option<f32>>>,
    target: ScrollTarget,
    thumb: Thumb,
}

#[derive(Default)]
struct BarState {
    hovered: bool,
    dragging: bool,
    last_track_bounds: Option<Bounds<Pixels>>,
}

/// The group of a short list whose scrollbar shows only while the pointer is over the list.
pub(crate) const LIST_GROUP: &str = "chat-list";

/// A scrollbar for a short list, such as a menu. Its parent has the group [`LIST_GROUP`].
pub(crate) fn render_list_scrollbar(
    id: impl Into<ElementId>,
    target: ScrollTarget,
    window: &mut Window,
    cx: &mut App,
) -> gpui::AnyElement {
    div()
        .absolute()
        .top_0()
        .bottom_0()
        .right_0()
        .w(px(STRIP_W))
        .opacity(0.)
        .group_hover(LIST_GROUP, |style| style.opacity(1.))
        .child(render_chat_scrollbar(id, target, window, cx))
        .into_any_element()
}

/// Renders a right-edge overlay scrollbar for `target` when its content overflows.
/// Returns a lightweight observer even when currently hidden so the bar appears as
/// soon as layout measures overflow or the user scrolls.
pub fn render_chat_scrollbar(
    id: impl Into<ElementId>,
    target: ScrollTarget,
    window: &mut Window,
    cx: &mut App,
) -> gpui::AnyElement {
    let drawn = target.metrics();
    let (viewport_h, max_y, scroll_y) = drawn;
    let track_h = (viewport_h - TRACK_PAD * 2.0).max(0.0);
    let content_h = viewport_h + max_y;
    let thumb_opt = thumb_geometry(content_h, viewport_h, scroll_y, track_h);

    let id_el: ElementId = id.into();
    let bar_state: Entity<BarState> =
        window.use_keyed_state((id_el.clone(), "zinc-sb"), cx, |_, _| BarState::default());
    let owner = bar_state.entity_id();
    let is_dragging_now = bar_state.read(cx).dragging;
    if is_dragging_now && !cx.has_active_drag() {
        target.end_drag();
        bar_state.update(cx, |s, _| s.dragging = false);
    }

    // Request another frame whenever scroll metrics change during layout/paint.
    let target_follow = target.clone();
    let follower = canvas(
        move |_, window, _| {
            let now = target_follow.metrics();
            if (now.0 - drawn.0).abs() > 0.5
                || (now.1 - drawn.1).abs() > 0.5
                || (now.2 - drawn.2).abs() > 0.5
            {
                window.request_animation_frame();
            }
        },
        |_, _, _, _| {},
    )
    .absolute()
    .top_0()
    .left_0()
    .size_0();

    let Some(thumb) = thumb_opt else {
        return follower.into_any_element();
    };

    let state = bar_state.read(cx);
    let active = state.hovered || state.dragging;
    let colors = cx.theme().colors.clone();
    let thumb_w = if active { THUMB_ACTIVE_W } else { THUMB_IDLE_W };
    let thumb_color = if active {
        colors.fg_muted.opacity(0.72)
    } else {
        colors.fg_muted.opacity(0.42)
    };
    let thumb_top = TRACK_PAD + thumb.top;
    let right_inset = if active { 2.0 } else { 3.0 };

    let target_drag = target.clone();
    let target_track = target.clone();
    let target_move = target;
    let state_hover = bar_state.clone();
    let state_bounds = bar_state.clone();
    let state_track = bar_state.clone();
    let state_drag_start = bar_state.clone();
    let state_drag_end = bar_state;

    let thumb_el = div()
        .id(SharedString::from(format!("{id_el:?}-thumb")))
        .absolute()
        .top(px(thumb_top))
        .right(px(right_inset))
        .w(px(thumb_w))
        .h(px(thumb.len))
        .rounded_full()
        .bg(thumb_color)
        .on_drag(
            ThumbDrag {
                owner,
                start_thumb_top: thumb.top,
                anchor_y: Rc::new(Cell::new(None)),
                target: target_drag.clone(),
                thumb,
            },
            move |_, _, _, cx| {
                target_drag.begin_drag();
                state_drag_start.update(cx, |s, _| s.dragging = true);
                cx.new(|_| EmptyView)
            },
        );

    let measure_bounds = canvas(
        move |bounds, _, cx| {
            state_bounds.update(cx, |s, _| s.last_track_bounds = Some(bounds));
        },
        |_, _, _, _| {},
    )
    .absolute()
    .inset_0();

    div()
        .id(id_el)
        .absolute()
        .top_0()
        .bottom_0()
        .right_0()
        .w(px(STRIP_W))
        .block_mouse_except_scroll()
        .on_hover(move |hovered, _, cx| {
            state_hover.update(cx, |s, cx| {
                if s.hovered != *hovered {
                    s.hovered = *hovered;
                    cx.notify();
                }
            });
        })
        .on_mouse_down(MouseButton::Left, move |event: &MouseDownEvent, window, cx| {
            let Some(bounds) = state_track.read(cx).last_track_bounds else {
                return;
            };
            let local_y = f32::from(event.position.y - bounds.origin.y) - TRACK_PAD;
            let in_thumb = local_y >= thumb.top && local_y <= thumb.top + thumb.len;
            if !in_thumb {
                let target_offset = offset_for_track_click(&thumb, local_y);
                target_track.set_scroll_y(target_offset);
                window.refresh();
            }
        })
        .on_drag_move(move |event: &gpui::DragMoveEvent<ThumbDrag>, window, cx| {
            let drag = event.drag(cx);
            if drag.owner != owner {
                return;
            }
            let local_y = f32::from(event.event.position.y - event.bounds.origin.y) - TRACK_PAD;
            let anchor = match drag.anchor_y.get() {
                Some(a) => a,
                None => {
                    drag.anchor_y.set(Some(local_y));
                    local_y
                }
            };
            let new_top = drag.start_thumb_top + (local_y - anchor);
            let new_offset = offset_for_thumb_top(&drag.thumb, new_top);
            drag.target.set_scroll_y(new_offset);
            window.refresh();
        })
        .when(active, |el| {
            el.on_mouse_up(MouseButton::Left, move |_, window, cx| {
                target_move.end_drag();
                state_drag_end.update(cx, |s, _| s.dragging = false);
                window.refresh();
            })
        })
        .child(measure_bounds)
        .child(thumb_el)
        .child(follower)
        .into_any_element()
}
