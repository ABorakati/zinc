//! Synthesized kinetic scroll inertia for phaseless pointer wheel streams.
//!
//! Desktop platforms with native gesture phases (macOS AppKit, Windows DirectManipulation, and
//! Zinc's Wayland `gpui_linux` backend) emit `TouchPhase::Started` / `Ended` and synthesize their
//! own momentum. Browser WASM (`gpui_web`) and X11, however, receive only phaseless
//! `TouchPhase::Moved` wheel events — and on Linux (Wayland/X11) browsers never dispatch synthetic
//! momentum `wheel` events after fingers lift from a trackpad when the canvas calls
//! `event.preventDefault()`.
//!
//! This module provides frame-rate-independent exponential-friction coasting matching Zinc's
//! Wayland desktop physics (`KINETIC_FRICTION = 2.2 s^-1`), while guaranteeing zero interference
//! when native OS/browser momentum is already arriving:
//! * Platforms that emit `TouchPhase::Started` / `Ended` / `Cancelled` disable the fallback.
//! * `ScrollSource::Touch` (already handled by GPUI's `TouchGestureRecognizer`) is ignored.
//! * Discrete mouse wheel events (`ScrollDelta::Lines`, single isolated clicks, or quantized
//!   browser mouse-wheel notches like `±100` / `±120` px) never fling.
//! * Browsers that already emit native decelerating `wheel` tails (macOS Safari/Chrome/Firefox,
//!   Windows Precision Touchpad) continuously reset the lift timeout and trigger the monotonic
//!   decay detector, suppressing any double-fling.

use std::{cell::RefCell, rc::Rc};

use gpui::{
    App, DispatchPhase, Div, HitboxBehavior, IntoElement, MouseDownEvent, ParentElement,
    ScrollEvent, ScrollHandle, ScrollSource, Styled, TouchPhase, Window, canvas, div, point, px,
};
use web_time::Instant;

use crate::overscroll::{ElasticScroll, ScrollEdges, elastic_listener, stretch_layer};

/// Exponential friction coefficient (s^-1), matching `gpui_linux/src/linux/wayland/scroll.rs`.
/// Total glide distance for initial speed `v` is `(v - stop) / k`:
/// e.g. 1500 px/s -> ~675 px over ~2.1 s, 2000 px/s -> ~902 px.
pub const KINETIC_FRICTION: f32 = 2.2;

/// Minimum tracked swipe speed (px/s) required to start kinetic coasting after lift.
pub const KINETIC_MIN_START_PX_S: f32 = 140.0;

/// Maximum initial coasting speed (px/s) to guard against timestamp jitter spikes.
pub const KINETIC_MAX_START_PX_S: f32 = 5500.0;

/// Speed (px/s) below which kinetic coasting stops cleanly.
pub const KINETIC_STOP_PX_S: f32 = 15.0;

/// Exponential moving average time constant (seconds) for swipe velocity smoothing.
const VELOCITY_EMA_TAU_SECS: f32 = 0.030;

/// Sub-millisecond coalesced events are accumulated instead of dividing by ~0.
const MIN_SAMPLE_DT_SECS: f32 = 0.001;

/// A pause longer than this between wheel events starts a fresh gesture.
const MAX_SAMPLE_GAP_SECS: f32 = 0.075;

/// Bounds on the adaptive finger-lift timeout (seconds).
const MIN_LIFT_TIMEOUT_SECS: f32 = 0.034;
const MAX_LIFT_TIMEOUT_SECS: f32 = 0.052;
const LIFT_TIMEOUT_GAP_MULT: f32 = 2.2;

/// Maximum single coasting integration step (seconds) so frame stalls never teleport the list.
const MAX_FRAME_DT_SECS: f32 = 0.050;

/// Monotonic deceleration tail detector thresholds for identifying native browser momentum
/// (macOS Safari/Chrome/Firefox, Windows Precision Touchpad) in phaseless `Moved` streams.
const NATIVE_DECAY_STEPS: u8 = 5;
const NATIVE_STRICT_DROPS: u8 = 3;
const NATIVE_DECAY_ABS_RATIO: f32 = 0.50;
const NATIVE_DECAY_RATE_RATIO: f32 = 0.45;

/// One integrated kinetic scroll step.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct InertiaStep {
    /// Vertical pixel delta in GPUI `ScrollEvent` sign convention (`< 0` scrolls down, `> 0` up).
    pub dy: f32,
    /// Instantaneous velocity (px/s, signed like `dy`) at the start of this step.
    pub velocity: f32,
}

/// Result of clamping a vertical scroll delta against `[ -max_y, 0.0 ]`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ClampedScrollStep {
    /// New clamped scroll offset (`0.0` at top, `-max_y` at bottom).
    pub next_y: f32,
    /// Actual delta applied (`next_y - cur_y`).
    pub applied_dy: f32,
    /// True if the step hit or was already pinned at the top or bottom boundary.
    pub hit_boundary: bool,
}

/// Clamp a vertical scroll step `dy` (`< 0` down, `> 0` up) onto a container with current offset
/// `cur_y` (`0.0` at top, `-max_y` at bottom) and maximum scrollable distance `max_y >= 0.0`.
pub fn clamp_scroll_step(cur_y: f32, max_y: f32, dy: f32) -> ClampedScrollStep {
    if !cur_y.is_finite() || !max_y.is_finite() || !dy.is_finite() || max_y <= 0.5 {
        let safe_max = if max_y.is_finite() && max_y > 0.0 {
            max_y
        } else {
            0.0
        };
        let safe_cur = if cur_y.is_finite() {
            cur_y.clamp(-safe_max, 0.0)
        } else {
            0.0
        };
        return ClampedScrollStep {
            next_y: safe_cur,
            applied_dy: 0.0,
            hit_boundary: true,
        };
    }

    let clamped_cur = cur_y.clamp(-max_y, 0.0);
    if dy == 0.0 {
        return ClampedScrollStep {
            next_y: clamped_cur,
            applied_dy: 0.0,
            hit_boundary: false,
        };
    }

    let next_y = (clamped_cur + dy).clamp(-max_y, 0.0);
    let applied_dy = next_y - clamped_cur;
    let hit_top = dy > 0.0 && next_y >= -0.5;
    let hit_bottom = dy < 0.0 && next_y <= -max_y + 0.5;
    let hit_boundary = hit_top || hit_bottom || applied_dy.abs() < 0.01;

    ClampedScrollStep {
        next_y,
        applied_dy,
        hit_boundary,
    }
}

/// Heuristic for Chrome/Edge notched mouse wheel events that arrive in `DOM_DELTA_PIXEL` mode
/// (`deltaMode == 0`) with exact quantized jumps of `±100` or `±120` px and zero horizontal delta.
fn is_discrete_wheel_notch(dy: f32, dx: f32) -> bool {
    if dx.abs() >= 0.01 {
        return false;
    }
    let abs_dy = dy.abs();
    if abs_dy < 96.0 {
        return false;
    }
    let rem_100 = abs_dy % 100.0;
    let near_100 = rem_100 < 0.5 || (100.0 - rem_100) < 0.5;
    let rem_120 = abs_dy % 120.0;
    let near_120 = rem_120 < 0.5 || (120.0 - rem_120) < 0.5;
    near_100 || near_120
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
struct NativeDecayTrack {
    peak_abs: f32,
    peak_rate: f32,
    prev_abs: f32,
    prev_rate: f32,
    decay_steps: u8,
    strict_drops: u8,
    native_momentum: bool,
}

impl NativeDecayTrack {
    fn start(abs_dy: f32) -> Self {
        Self {
            peak_abs: abs_dy,
            peak_rate: 0.0,
            prev_abs: abs_dy,
            prev_rate: 0.0,
            decay_steps: 0,
            strict_drops: 0,
            native_momentum: false,
        }
    }

    fn update(&mut self, abs_dy: f32, rate: f32) {
        if self.native_momentum {
            // Inertia never accelerates: a sharp rise in both delta and rate signals a fresh swipe.
            let jumped_abs = abs_dy > self.prev_abs * 1.5 + 3.0;
            let jumped_rate = self.prev_rate == 0.0 || rate > self.prev_rate * 1.5 + 100.0;
            if jumped_abs && jumped_rate {
                *self = Self {
                    peak_abs: abs_dy,
                    peak_rate: rate,
                    prev_abs: abs_dy,
                    prev_rate: rate,
                    decay_steps: 0,
                    strict_drops: 0,
                    native_momentum: false,
                };
            } else {
                self.prev_abs = abs_dy;
                self.prev_rate = rate;
            }
            return;
        }

        let strictly_dropped_abs = abs_dy < self.prev_abs - 0.25;
        let strictly_dropped_rate = self.prev_rate > 0.0 && rate < self.prev_rate * 0.95;
        let strictly_dropped = strictly_dropped_abs || strictly_dropped_rate;
        let non_increasing = abs_dy <= self.prev_abs + 0.5
            || (self.prev_rate > 0.0 && rate <= self.prev_rate * 1.05);

        if strictly_dropped {
            self.decay_steps = self.decay_steps.saturating_add(1);
            self.strict_drops = self.strict_drops.saturating_add(1);
        } else if self.decay_steps > 0 && non_increasing {
            self.decay_steps = self.decay_steps.saturating_add(1);
        } else if !non_increasing {
            self.decay_steps = 0;
            self.strict_drops = 0;
            self.peak_abs = self.peak_abs.max(abs_dy);
            self.peak_rate = self.peak_rate.max(rate);
        }

        if self.peak_rate == 0.0 {
            self.peak_rate = rate;
        } else {
            self.peak_rate = self.peak_rate.max(rate);
        }
        self.peak_abs = self.peak_abs.max(abs_dy);

        if self.decay_steps >= NATIVE_DECAY_STEPS && self.strict_drops >= NATIVE_STRICT_DROPS {
            let dropped_abs = abs_dy < self.peak_abs * NATIVE_DECAY_ABS_RATIO;
            let dropped_rate =
                self.peak_rate > 0.0 && rate < self.peak_rate * NATIVE_DECAY_RATE_RATIO;
            if dropped_abs || dropped_rate {
                self.native_momentum = true;
            }
        }

        self.prev_abs = abs_dy;
        self.prev_rate = rate;
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct TrackState {
    sign: f32,
    last_time: f32,
    last_frame: Option<f32>,
    coalesced_dy: f32,
    sample_count: u32,
    avg_gap: f32,
    velocity: f32,
    all_discrete_wheel: bool,
    decay: NativeDecayTrack,
    armed: bool,
}

impl TrackState {
    fn new(dy: f32, dx: f32, now: f32) -> Self {
        Self {
            sign: dy.signum(),
            last_time: now,
            last_frame: None,
            coalesced_dy: 0.0,
            sample_count: 1,
            avg_gap: 1.0 / 60.0,
            velocity: 0.0,
            all_discrete_wheel: is_discrete_wheel_notch(dy, dx),
            decay: NativeDecayTrack::start(dy.abs()),
            armed: false,
        }
    }

    fn lift_timeout(&self) -> f32 {
        (self.avg_gap * LIFT_TIMEOUT_GAP_MULT).clamp(MIN_LIFT_TIMEOUT_SECS, MAX_LIFT_TIMEOUT_SECS)
    }

    fn refresh_armed(&mut self) {
        self.armed = self.sample_count >= 2
            && !self.all_discrete_wheel
            && !self.decay.native_momentum
            && self.velocity.is_finite()
            && self.velocity.abs() >= KINETIC_MIN_START_PX_S;
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
enum InertiaPhase {
    #[default]
    Idle,
    Tracking(TrackState),
    Coasting {
        velocity: f32,
        last_time: f32,
    },
}

/// Pure, GPUI-free kinetic scroll inertia state machine for one vertical scroll container.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct ScrollInertiaEngine {
    /// Set once the platform delivers any explicit gesture phase (`Started`/`Ended`/`Cancelled`).
    /// Those platforms already synthesize their own kinetic momentum, so fallback stays off.
    seen_native_phases: bool,
    phase: InertiaPhase,
}

impl ScrollInertiaEngine {
    pub fn new() -> Self {
        Self::default()
    }

    /// True while kinetic coasting is actively moving the scroll container.
    pub fn is_coasting(&self) -> bool {
        matches!(self.phase, InertiaPhase::Coasting { .. })
    }

    /// True while waiting for finger-lift timeout after a multi-sample swipe.
    pub fn is_armed(&self) -> bool {
        matches!(self.phase, InertiaPhase::Tracking(t) if t.armed)
    }

    /// True when the view must keep requesting animation frames (either armed or coasting).
    pub fn needs_animation_frame(&self) -> bool {
        self.is_armed() || self.is_coasting()
    }

    /// Current tracked or coasting velocity in px/s (signed like `ScrollEvent.delta.y`).
    pub fn velocity(&self) -> f32 {
        match self.phase {
            InertiaPhase::Idle => 0.0,
            InertiaPhase::Tracking(t) => t.velocity,
            InertiaPhase::Coasting { velocity, .. } => velocity,
        }
    }

    /// Immediately stop any active coasting or pending arm state. Returns `true` if active.
    pub fn cancel(&mut self) -> bool {
        let was_active = self.needs_animation_frame();
        self.phase = InertiaPhase::Idle;
        was_active
    }

    /// Called during `DispatchPhase::Capture` for every wheel event over the scroll container.
    /// Immediately cancels active coasting on any new wheel input (including edge/reverse/discrete
    /// wheel events) and notes native touch-phase platforms.
    pub fn on_capture_wheel(&mut self, phase: TouchPhase, source: ScrollSource) -> bool {
        if source != ScrollSource::Pointer {
            return self.cancel();
        }
        if phase != TouchPhase::Moved {
            self.seen_native_phases = true;
            return self.cancel();
        }
        if self.is_coasting() {
            self.phase = InertiaPhase::Idle;
            return true;
        }
        false
    }

    /// Record a vertical pixel wheel sample (`dy < 0` scrolls down, `dy > 0` scrolls up) that
    /// actually scrolled the container (not absorbed by overscroll or a nested child).
    /// Returns whether the engine now needs an animation frame.
    pub fn record_wheel(
        &mut self,
        dy: f32,
        dx: f32,
        phase: TouchPhase,
        source: ScrollSource,
        now: f32,
        edges: ScrollEdges,
    ) -> bool {
        if source != ScrollSource::Pointer {
            self.cancel();
            return false;
        }
        if phase != TouchPhase::Moved {
            self.seen_native_phases = true;
            self.cancel();
            return false;
        }
        if self.seen_native_phases {
            return false;
        }
        if !dy.is_finite() || !dx.is_finite() || !now.is_finite() || dy == 0.0 {
            return self.needs_animation_frame();
        }
        // Do not arm inertia when already pinned at the boundary in the scroll direction.
        if (dy > 0.0 && edges.top) || (dy < 0.0 && edges.bottom) {
            self.phase = InertiaPhase::Idle;
            return false;
        }

        let sign = dy.signum();
        match self.phase {
            InertiaPhase::Tracking(mut t)
                if t.sign == sign && now >= t.last_time && (now - t.last_time) <= MAX_SAMPLE_GAP_SECS =>
            {
                let dt = now - t.last_time;
                t.all_discrete_wheel &= is_discrete_wheel_notch(dy, dx);
                t.last_frame = None;
                if dt < MIN_SAMPLE_DT_SECS {
                    t.coalesced_dy += dy;
                    t.decay.peak_abs = t.decay.peak_abs.max(dy.abs());
                } else {
                    let effective_dy = t.coalesced_dy + dy;
                    t.coalesced_dy = 0.0;
                    let inst_v = effective_dy / dt;
                    if t.sample_count <= 1 {
                        t.avg_gap = dt;
                        t.velocity = inst_v;
                    } else {
                        t.avg_gap = 0.5 * (t.avg_gap + dt);
                        let alpha = 1.0 - (-dt / VELOCITY_EMA_TAU_SECS).exp();
                        t.velocity += alpha * (inst_v - t.velocity);
                    }
                    t.velocity = t
                        .velocity
                        .clamp(-KINETIC_MAX_START_PX_S, KINETIC_MAX_START_PX_S);
                    t.sample_count = t.sample_count.saturating_add(1);
                    t.last_time = now;
                    t.decay.update(effective_dy.abs(), inst_v.abs());
                    t.refresh_armed();
                }
                self.phase = InertiaPhase::Tracking(t);
            }
            _ => {
                // Fresh gesture (idle, interrupted coast, direction reversal, or long pause).
                self.phase = InertiaPhase::Tracking(TrackState::new(dy, dx, now));
            }
        }

        self.needs_animation_frame()
    }

    /// Advance the inertia engine to timestamp `now` (seconds on any monotonic clock).
    /// Returns `Some(InertiaStep)` when the scroll container should move on this frame.
    pub fn advance(&mut self, now: f32) -> Option<InertiaStep> {
        if !now.is_finite() {
            return None;
        }
        match self.phase {
            InertiaPhase::Idle => None,
            InertiaPhase::Tracking(mut t) => {
                if !t.armed {
                    return None;
                }
                let idle = (now - t.last_time).max(0.0);
                let timeout = t.lift_timeout();
                if idle < timeout {
                    t.last_frame = Some(now);
                    self.phase = InertiaPhase::Tracking(t);
                    return None;
                }

                // Finger lift inferred: transition smoothly from armed tracking to coasting.
                let frame_dt = t
                    .last_frame
                    .map(|prev| (now - prev).max(0.0))
                    .unwrap_or(0.0);
                let step_dt = if frame_dt > 0.0 {
                    frame_dt.min(idle)
                } else {
                    idle - timeout
                }
                .clamp(0.001, MAX_FRAME_DT_SECS);

                let v0 = t
                    .velocity
                    .clamp(-KINETIC_MAX_START_PX_S, KINETIC_MAX_START_PX_S);
                self.integrate_step(v0, step_dt, now)
            }
            InertiaPhase::Coasting {
                velocity,
                last_time,
            } => {
                let dt = (now - last_time).clamp(0.0, MAX_FRAME_DT_SECS);
                if dt <= 0.0 {
                    return None;
                }
                self.integrate_step(velocity, dt, now)
            }
        }
    }

    fn integrate_step(&mut self, velocity: f32, dt: f32, now: f32) -> Option<InertiaStep> {
        if !velocity.is_finite() || velocity.abs() < KINETIC_STOP_PX_S {
            self.phase = InertiaPhase::Idle;
            return None;
        }
        let decay = (-KINETIC_FRICTION * dt).exp();
        let dy = velocity * (1.0 - decay) / KINETIC_FRICTION;
        let next_v = velocity * decay;
        if !next_v.is_finite() || next_v.abs() < KINETIC_STOP_PX_S {
            self.phase = InertiaPhase::Idle;
        } else {
            self.phase = InertiaPhase::Coasting {
                velocity: next_v,
                last_time: now,
            };
        }
        Some(InertiaStep { dy, velocity })
    }
}

#[derive(Default)]
struct Shared {
    engine: ScrollInertiaEngine,
    epoch: Option<Instant>,
}

impl Shared {
    fn secs(&mut self, now: Instant) -> f32 {
        let epoch = *self.epoch.get_or_insert(now);
        now.saturating_duration_since(epoch).as_secs_f32()
    }
}

/// View-owned handle for synthesized kinetic scroll inertia on one vertical scroll container.
/// Cheap to clone; every clone shares the same inertia state.
#[derive(Clone, Default)]
pub struct ScrollInertia(Rc<RefCell<Shared>>);

impl ScrollInertia {
    pub fn new() -> Self {
        Self::default()
    }

    /// Immediately cancel any active coasting or armed swipe.
    pub fn cancel(&self) -> bool {
        self.0.borrow_mut().engine.cancel()
    }

    /// Whether kinetic coasting is currently driving the scroll container.
    pub fn is_coasting(&self) -> bool {
        self.0.borrow().engine.is_coasting()
    }

    /// Advance inertia once per rendered frame, requesting the next animation frame while armed
    /// or coasting. Returns the vertical pixel step to apply on this frame, if any.
    pub fn frame(&self, window: &Window, cx: &App) -> Option<InertiaStep> {
        let now = cx.background_executor().now();
        let mut shared = self.0.borrow_mut();
        if !shared.engine.needs_animation_frame() {
            return None;
        }
        let secs = shared.secs(now);
        let step = shared.engine.advance(secs);
        if shared.engine.needs_animation_frame() {
            window.request_animation_frame();
        }
        step
    }

    /// Convenience helper for `ScrollHandle`-backed containers (`div().overflow_y_scroll()`,
    /// `UniformListScrollHandle.base_handle`, etc.): advances inertia, applies the clamped offset
    /// to `handle`, stops cleanly on boundary contact, and optionally triggers an elastic bounce.
    /// Returns the actual applied vertical delta in pixels (`0.0` when idle or blocked).
    pub fn frame_handle(
        &self,
        handle: &ScrollHandle,
        elastic: Option<(&ElasticScroll, bool)>,
        window: &Window,
        cx: &App,
    ) -> f32 {
        let Some(step) = self.frame(window, cx) else {
            return 0.0;
        };
        let cur = handle.offset();
        let max_y = f32::from(handle.max_offset().y);
        let clamped = clamp_scroll_step(f32::from(cur.y), max_y, step.dy);
        if clamped.applied_dy.abs() > 0.01 {
            handle.set_offset(point(cur.x, px(clamped.next_y)));
            crate::glass::notify_scroll_activity();
        }
        if clamped.hit_boundary {
            self.cancel();
            if let Some((elastic_scroll, elastic_on)) = elastic
                && elastic_on
                && !cx.reduce_motion()
                && step.velocity.abs() > 200.0
            {
                elastic_scroll.bounce_from_momentum(step.dy, step.velocity);
            }
        }
        clamped.applied_dy
    }
}

/// Invisible listener layer feeding vertical pointer wheel events into `inertia` and cancelling
/// active coasting on clicks or new scroll gestures.
///
/// Place this **before** [`elastic_listener`] and the scroll container inside a `relative()` box:
/// * In `Capture`, it cancels active coasting immediately on any new scroll or mouse-down event.
/// * In `Bubble` (which runs in reverse registration order, after children and the scroll
///   container), it records only wheel events that were not stopped by `elastic_listener` or a
///   nested scrollable child.
pub fn inertia_listener<F>(inertia: &ScrollInertia, edges: F) -> impl IntoElement + use<F>
where
    F: Fn() -> ScrollEdges + 'static,
{
    let inertia = inertia.clone();
    canvas(
        |bounds, window, _cx| window.insert_hitbox(bounds, HitboxBehavior::Normal),
        move |_bounds, hitbox, window, _cx| {
            let view = window.current_view();
            let wheel = inertia.clone();
            window.on_mouse_event(move |event: &ScrollEvent, phase, window, cx| {
                if !hitbox.should_handle_scroll(window) {
                    return;
                }
                match phase {
                    DispatchPhase::Capture => {
                        let cancelled = wheel
                            .0
                            .borrow_mut()
                            .engine
                            .on_capture_wheel(event.touch_phase, event.source);
                        if cancelled {
                            cx.notify(view);
                        }
                    }
                    DispatchPhase::Bubble => {
                        let mods = event.modifiers;
                        if mods.shift || mods.control || mods.platform || mods.alt {
                            return;
                        }
                        if !event.delta.precise() {
                            return;
                        }
                        let delta = event.delta.pixel_delta(window.line_height());
                        if delta.y == px(0.) || delta.x.abs() > delta.y.abs() {
                            return;
                        }
                        let now = cx.background_executor().now();
                        let mut shared = wheel.0.borrow_mut();
                        let secs = shared.secs(now);
                        let needs_frame = shared.engine.record_wheel(
                            f32::from(delta.y),
                            f32::from(delta.x),
                            event.touch_phase,
                            event.source,
                            secs,
                            edges(),
                        );
                        drop(shared);
                        if needs_frame {
                            cx.notify(view);
                        }
                    }
                }
            });
            let press = inertia.clone();
            window.on_mouse_event(move |_: &MouseDownEvent, phase, _window, cx| {
                if phase == DispatchPhase::Capture && press.cancel() {
                    cx.notify(view);
                }
            });
        },
    )
    .absolute()
    .inset_0()
}

/// Like [`crate::elastic_viewport`], with synthesized kinetic scroll inertia wired in alongside
/// elastic overscroll for containers backed by a [`ScrollHandle`].
pub fn elastic_viewport_with_inertia<F>(
    elastic: &ElasticScroll,
    inertia: &ScrollInertia,
    stretch: f32,
    edges: F,
    child: impl IntoElement,
) -> Div
where
    F: Fn() -> ScrollEdges + Clone + 'static,
{
    div()
        .relative()
        .flex()
        .flex_col()
        .flex_1()
        .min_h_0()
        .w_full()
        .overflow_hidden()
        .child(inertia_listener(inertia, edges.clone()))
        .child(elastic_listener(elastic, edges))
        .child(stretch_layer(stretch, child))
}

#[cfg(test)]
mod tests {
    use super::*;

    const MID: ScrollEdges = ScrollEdges {
        top: false,
        bottom: false,
    };
    const TOP: ScrollEdges = ScrollEdges {
        top: true,
        bottom: false,
    };
    const BOTTOM: ScrollEdges = ScrollEdges {
        top: false,
        bottom: true,
    };

    fn feed_swipe(
        engine: &mut ScrollInertiaEngine,
        deltas: &[f32],
        dt: f32,
        start_time: f32,
        edges: ScrollEdges,
    ) -> f32 {
        let mut t = start_time;
        for &dy in deltas {
            engine.on_capture_wheel(TouchPhase::Moved, ScrollSource::Pointer);
            engine.record_wheel(dy, 0.0, TouchPhase::Moved, ScrollSource::Pointer, t, edges);
            t += dt;
        }
        t - dt
    }

    #[test]
    fn velocity_tracking_converges_to_constant_swipe_speed() {
        let mut engine = ScrollInertiaEngine::new();
        // 1000 px/s downward: -16 px every 16 ms for 12 frames.
        let deltas = [-16.0; 12];
        let _last = feed_swipe(&mut engine, &deltas, 0.016, 0.0, MID);
        assert!(engine.is_armed(), "steady fast swipe should arm inertia");
        let v = engine.velocity();
        assert!(
            (v + 1000.0).abs() < 40.0,
            "expected ~ -1000 px/s, got {v}"
        );
    }

    #[test]
    fn inertia_coasts_smoothly_and_is_frame_rate_independent() {
        let run = |frame_dt: f32| -> (f32, usize) {
            let mut engine = ScrollInertiaEngine::new();
            // 1500 px/s downward: -24 px every 16 ms.
            let last = feed_swipe(&mut engine, &[-24.0; 10], 0.016, 0.0, MID);
            assert!(engine.is_armed());
            let mut t = last;
            let mut total = 0.0;
            let mut coast_frames = 0usize;
            for _ in 0..400 {
                t += frame_dt;
                if let Some(step) = engine.advance(t) {
                    assert!(step.dy < 0.0, "must coast downward, got {}", step.dy);
                    total += step.dy;
                    coast_frames += 1;
                }
                if !engine.needs_animation_frame() {
                    break;
                }
            }
            assert!(!engine.needs_animation_frame(), "inertia must settle");
            (total, coast_frames)
        };

        let (dist_60hz, frames_60hz) = run(1.0 / 60.0);
        let (dist_120hz, frames_120hz) = run(1.0 / 120.0);
        assert!(frames_60hz > 40, "expected smooth multi-frame glide, got {frames_60hz}");
        assert!(frames_120hz > frames_60hz);
        // Expected analytical total: -(1500 - 15) / 2.2 ≈ -675 px.
        assert!(
            dist_60hz < -620.0 && dist_60hz > -720.0,
            "unexpected 60 Hz glide distance: {dist_60hz}"
        );
        assert!(
            (dist_60hz - dist_120hz).abs() < 15.0,
            "60 Hz ({dist_60hz}) and 120 Hz ({dist_120hz}) glide distances should match"
        );
    }

    #[test]
    fn slow_swipe_below_threshold_does_not_coast() {
        let mut engine = ScrollInertiaEngine::new();
        // ~62.5 px/s (-1 px every 16 ms), well below KINETIC_MIN_START_PX_S.
        let last = feed_swipe(&mut engine, &[-1.0; 10], 0.016, 0.0, MID);
        assert!(!engine.is_armed());
        assert!(engine.advance(last + 0.1).is_none());
    }

    #[test]
    fn single_wheel_click_and_discrete_browser_notches_do_not_coast() {
        let mut engine = ScrollInertiaEngine::new();
        // Single wheel event (even large) must never arm.
        engine.record_wheel(-120.0, 0.0, TouchPhase::Moved, ScrollSource::Pointer, 0.0, MID);
        assert!(!engine.is_armed());
        assert!(engine.advance(0.1).is_none());

        // Repeated Chrome discrete mouse-wheel notches (±100 px or ±120 px, dx = 0).
        let mut engine2 = ScrollInertiaEngine::new();
        let last = feed_swipe(&mut engine2, &[-100.0, -100.0, -100.0], 0.040, 0.0, MID);
        assert!(!engine2.is_armed(), "quantized ±100 px mouse notches must not fling");
        assert!(engine2.advance(last + 0.1).is_none());

        let mut engine3 = ScrollInertiaEngine::new();
        let last3 = feed_swipe(&mut engine3, &[-120.0, -120.0, -120.0], 0.040, 0.0, MID);
        assert!(!engine3.is_armed(), "quantized ±120 px mouse notches must not fling");
        assert!(engine3.advance(last3 + 0.1).is_none());
    }

    #[test]
    fn native_phased_platform_and_touch_source_never_trigger_fallback() {
        // Desktop Wayland / macOS / Windows emit TouchPhase::Started / Ended.
        let mut engine = ScrollInertiaEngine::new();
        engine.on_capture_wheel(TouchPhase::Started, ScrollSource::Pointer);
        engine.record_wheel(-20.0, 0.0, TouchPhase::Started, ScrollSource::Pointer, 0.0, MID);
        for i in 1..=6 {
            let t = i as f32 * 0.016;
            engine.on_capture_wheel(TouchPhase::Moved, ScrollSource::Pointer);
            engine.record_wheel(-24.0, 0.0, TouchPhase::Moved, ScrollSource::Pointer, t, MID);
        }
        assert!(
            !engine.is_armed(),
            "native phased platforms must never arm phaseless fallback"
        );
        assert!(engine.advance(0.3).is_none());

        // Touchscreen events (ScrollSource::Touch) already have GPUI TouchGestureRecognizer fling.
        let mut touch_engine = ScrollInertiaEngine::new();
        for i in 0..8 {
            let t = i as f32 * 0.016;
            touch_engine.on_capture_wheel(TouchPhase::Moved, ScrollSource::Touch);
            touch_engine.record_wheel(-24.0, 0.0, TouchPhase::Moved, ScrollSource::Touch, t, MID);
        }
        assert!(!touch_engine.is_armed());
        assert!(touch_engine.advance(0.3).is_none());
    }

    #[test]
    fn native_browser_decelerating_wheel_tail_does_not_double_fling() {
        let mut engine = ScrollInertiaEngine::new();
        // Fast flick on macOS/Windows browser: 32 px/frame (~2000 px/s).
        let mut t = feed_swipe(&mut engine, &[-16.0, -28.0, -34.0, -32.0], 0.016, 0.0, MID);
        assert!(engine.is_armed());

        // Browser emits native decelerating momentum wheel events every 16 ms.
        let mut dy = -28.0_f32;
        for _ in 0..18 {
            t += 0.016;
            engine.on_capture_wheel(TouchPhase::Moved, ScrollSource::Pointer);
            engine.record_wheel(dy, 0.0, TouchPhase::Moved, ScrollSource::Pointer, t, MID);
            // Advance at each frame during native tail: must never inject synthetic steps!
            assert!(
                engine.advance(t).is_none(),
                "must not inject synthetic coasting while native browser wheel tail arrives"
            );
            dy *= 0.86;
        }
        // Even if the browser stops emitting abruptly at ~200 px/s, decay detector disarmed it.
        assert!(
            !engine.is_armed(),
            "monotonic native decay tail must disarm fallback inertia"
        );
        assert!(engine.advance(t + 0.1).is_none());
    }

    #[test]
    fn cancellation_on_click_touch_new_wheel_and_direction_reversal() {
        let mut engine = ScrollInertiaEngine::new();
        let last = feed_swipe(&mut engine, &[-24.0; 8], 0.016, 0.0, MID);
        // Enter coasting.
        let t_coast = last + 0.06;
        let step = engine.advance(t_coast).expect("should start coasting");
        assert!(step.dy < 0.0);
        assert!(engine.is_coasting());

        // 1. Click / scrollbar drag cancels immediately.
        assert!(engine.cancel());
        assert!(!engine.is_coasting());
        assert!(!engine.needs_animation_frame());
        assert!(engine.advance(t_coast + 0.016).is_none());

        // 2. Restart coasting, then reverse direction with new wheel event.
        let last2 = feed_swipe(&mut engine, &[-24.0; 8], 0.016, 1.0, MID);
        let t_coast2 = last2 + 0.06;
        assert!(engine.advance(t_coast2).is_some());
        assert!(engine.is_coasting());

        // Capture cancels coasting; reverse upward swipe starts fresh in opposite direction.
        assert!(engine.on_capture_wheel(TouchPhase::Moved, ScrollSource::Pointer));
        assert!(!engine.is_coasting());
        let last_up = feed_swipe(&mut engine, &[20.0; 6], 0.016, t_coast2 + 0.016, MID);
        assert!(engine.velocity() > 0.0, "velocity should reverse cleanly");
        let up_step = engine.advance(last_up + 0.06).expect("should coast upward");
        assert!(up_step.dy > 0.0);

        // 3. New Touch event cancels active coasting immediately.
        assert!(engine.on_capture_wheel(TouchPhase::Started, ScrollSource::Touch));
        assert!(!engine.is_coasting());
        assert!(engine.advance(last_up + 0.10).is_none());
    }

    #[test]
    fn boundary_clamping_stops_at_top_and_bottom() {
        // Coasting downward toward bottom (max_y = 500, currently at -485).
        let clamped = clamp_scroll_step(-485.0, 500.0, -40.0);
        assert!((clamped.next_y + 500.0).abs() < 1e-4);
        assert!((clamped.applied_dy + 15.0).abs() < 1e-4);
        assert!(clamped.hit_boundary);

        // Coasting upward toward top (currently at -10).
        let clamped_top = clamp_scroll_step(-10.0, 500.0, 35.0);
        assert!(clamped_top.next_y.abs() < 1e-4);
        assert!((clamped_top.applied_dy - 10.0).abs() < 1e-4);
        assert!(clamped_top.hit_boundary);

        // Mid-list coasting does not hit boundary.
        let mid = clamp_scroll_step(-200.0, 500.0, -25.0);
        assert!((mid.next_y + 225.0).abs() < 1e-4);
        assert!((mid.applied_dy + 25.0).abs() < 1e-4);
        assert!(!mid.hit_boundary);

        // Already pinned at top/bottom edge: record_wheel refuses to arm outward.
        let mut engine = ScrollInertiaEngine::new();
        let _ = feed_swipe(&mut engine, &[24.0; 6], 0.016, 0.0, TOP);
        assert!(!engine.is_armed(), "must not arm upward fling at top edge");
        let _ = feed_swipe(&mut engine, &[-24.0; 6], 0.016, 0.5, BOTTOM);
        assert!(!engine.is_armed(), "must not arm downward fling at bottom edge");
    }
}
