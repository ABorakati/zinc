//! Elastic ("rubber band") overscroll for scrolling views.
//!
//! Scrolling past the top or bottom of a list stretches the content a little, with growing
//! resistance, and springs back once the wheel or touchpad input stops.
//!
//! Speed matters the way it does on macOS, iOS and in Chromium: each wheel step past the edge
//! stretches with the rubber-band curve (UIScrollView's `(1 - 1/(x c/d + 1)) d`, c = 0.55), and
//! when fast input stops its momentum carries on: the raw overflow coasts outward, slowing with
//! an exponential decay (as iOS momentum and Chromium's `ElasticOverscrollController` do), still
//! through the same curve, and the spring takes over at the speed the coast ended with. A quick
//! flick therefore bounces further out before it returns; a slow push settles straight back. The
//! pause before the return follows the pace of the input: a fast stream lets go after about
//! 30 ms, slow wheel clicks after up to 80 ms.
//!
//! The effect is purely visual: the content is shifted by the stretch while the real scroll
//! offset never changes, so scrollbar thumbs and scroll-position logic do not move.
//!
//! Three layers:
//! * pure functions and [`Overscroll`] (the physics, no GPUI, unit tested);
//! * [`ElasticScroll`], the small handle a view owns: it holds the state, steps it once per
//!   rendered frame and asks GPUI for the next frame only while something is moving;
//! * [`elastic_listener`] / [`stretch_layer`] / [`elastic_viewport`], the elements that feed wheel
//!   input into the handle and draw the shifted content.

use std::{cell::RefCell, rc::Rc};

use gpui::{
    App, DispatchPhase, Div, HitboxBehavior, IntoElement, MouseDownEvent, ParentElement,
    ScrollEvent, ScrollHandle, Styled, Window, canvas, div, px,
};
use web_time::Instant;

/// The most the content can be stretched, in pixels. The stretch approaches this without ever
/// reaching it.
pub const MAX_STRETCH: f32 = 80.0;

/// How much of the first pixels of wheel input shows as stretch (the slope at zero).
const RESISTANCE: f32 = 0.55;
/// How long a stretch from a single wheel step holds before it springs back.
const FIRST_HOLD_SECS: f32 = 0.05;
/// After several steps the hold is this many times the time between them, kept within
/// [`MIN_HOLD_SECS`, `MAX_HOLD_SECS`]: input that stops is noticed quickly, without letting go
/// between the clicks of a slow wheel.
const HOLD_PER_GAP: f32 = 1.5;
const MIN_HOLD_SECS: f32 = 0.03;
const MAX_HOLD_SECS: f32 = 0.08;
/// Steps closer together than this arrived in the same burst: they add to the stretch but say
/// nothing about speed.
const MIN_STEP_SECS: f32 = 1.0 / 240.0;
/// Input still moving outward faster than this (raw wheel pixels per second) when it stops
/// coasts on: the content carries on outward against the same resistance before it returns.
const COAST_MIN_SPEED: f32 = 400.0;
/// The fastest raw speed a coast starts with.
const MAX_COAST_SPEED: f32 = 4000.0;
/// Time constant of the coast's slowdown, seconds (iOS-style momentum decay).
const COAST_DECAY_SECS: f32 = 0.06;
/// The fastest outward or inward speed the spring-back starts with, in pixels per second.
const MAX_RELEASE_SPEED: f32 = 2000.0;
/// Natural frequency of the critically damped spring-back, per second. Starting at rest it
/// settles from the full stretch in about 210 ms.
const SPRING_RATE: f32 = 34.0;
/// A stretch smaller than this many pixels counts as settled.
const REST_BELOW: f32 = 0.5;
/// A frame longer than this is stepped as this long, so a stall does not skip the animation.
const MAX_FRAME_SECS: f32 = 0.05;

/// Displayed stretch for a raw `overflow` of wheel movement past the edge. Odd (the sign is kept),
/// strictly increasing, flatter the further it goes and always below [`MAX_STRETCH`].
pub fn stretch_for(overflow: f32) -> f32 {
    let x = overflow.abs();
    let s = MAX_STRETCH * (1.0 - 1.0 / (1.0 + RESISTANCE * x / MAX_STRETCH));
    s.min(MAX_STRETCH).copysign(overflow)
}

/// The raw overflow that [`stretch_for`] turns into `stretch`: how much wheel movement a stretch
/// already on screen is worth.
pub fn overflow_for(stretch: f32) -> f32 {
    let s = stretch.abs().min(MAX_STRETCH * 0.999);
    (MAX_STRETCH / RESISTANCE * s / (MAX_STRETCH - s)).copysign(stretch)
}

/// The stretch `elapsed` seconds into a critically damped spring-back from `from`, which starts
/// moving at `speed` pixels per second (same sign as `from` is outward). It never crosses zero
/// and never passes [`MAX_STRETCH`]; with an outward `speed` it first carries on outward, further
/// the faster it was going, then returns.
pub fn spring_back(from: f32, speed: f32, elapsed: f32) -> f32 {
    let t = elapsed.max(0.0);
    let x = (from + (speed + SPRING_RATE * from) * t) * (-SPRING_RATE * t).exp();
    if x * from <= 0.0 {
        return 0.0;
    }
    x.clamp(-MAX_STRETCH, MAX_STRETCH)
}

/// When a spring-back from `from` at `speed` is furthest out (zero when it starts moving back).
fn spring_peak_secs(from: f32, speed: f32) -> f32 {
    if speed * from <= 0.0 {
        return 0.0;
    }
    speed / (SPRING_RATE * (speed + SPRING_RATE * from))
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Phase {
    Rest,
    /// Input is arriving (or arrived less than the hold ago).
    Held {
        /// Seconds since the last step.
        idle: f32,
        overflow: f32,
        /// Average seconds between steps (0 until there were two).
        gap: f32,
        /// Average raw speed of the input, wheel pixels per second (positive is outward).
        speed: f32,
    },
    /// Input stopped while moving fast: the raw overflow keeps going at `speed`, slowing down.
    Coasting {
        overflow: f32,
        speed: f32,
    },
    /// The stretch springs back from `from`, starting at `speed`.
    Releasing {
        from: f32,
        speed: f32,
        elapsed: f32,
    },
}

/// The overscroll physics for one scroll container. Positive stretch is content pulled down
/// (scrolled past the top), negative is content pushed up (scrolled past the bottom).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Overscroll {
    phase: Phase,
}

impl Default for Overscroll {
    fn default() -> Self {
        Self { phase: Phase::Rest }
    }
}

impl Overscroll {
    /// The stretch to draw now, in pixels.
    pub fn stretch(&self) -> f32 {
        match self.phase {
            Phase::Rest => 0.0,
            Phase::Held { overflow, .. } | Phase::Coasting { overflow, .. } => {
                stretch_for(overflow)
            }
            Phase::Releasing {
                from,
                speed,
                elapsed,
            } => spring_back(from, speed, elapsed),
        }
    }

    /// Whether there is anything to animate or to hold.
    pub fn is_active(&self) -> bool {
        self.phase != Phase::Rest
    }

    /// Move the raw overflow by `delta` (same sign as the stretch pulls further, opposite sign
    /// relaxes it). Starts a stretch from rest, and takes over a coast or spring-back in
    /// progress. The stretch ends at rest when `delta` brings it back to zero. The time since
    /// the previous step gives the input's speed, which decides whether it coasts on.
    pub fn push(&mut self, delta: f32) {
        let (current, mut gap, mut speed, idle) = match self.phase {
            Phase::Rest => (0.0, 0.0, 0.0, 0.0),
            Phase::Held {
                idle,
                overflow,
                gap,
                speed,
            } => (overflow, gap, speed, idle),
            Phase::Coasting { overflow, .. } => (overflow, 0.0, 0.0, 0.0),
            Phase::Releasing { .. } => (overflow_for(self.stretch()), 0.0, 0.0, 0.0),
        };
        let next = current + delta;
        let crossed = current != 0.0 && next.signum() != current.signum();
        if next == 0.0 || crossed {
            self.phase = Phase::Rest;
            return;
        }
        if idle >= MIN_STEP_SECS {
            // Outward is the stretch's own direction.
            let now = delta.abs().copysign(delta * next) / idle;
            if gap > 0.0 {
                gap = 0.5 * (gap + idle);
                speed = 0.5 * (speed + now);
            } else {
                gap = idle;
                speed = now;
            }
        }
        self.phase = Phase::Held {
            idle: 0.0,
            overflow: next,
            gap,
            speed,
        };
    }

    /// Start the spring-back now, from the stretch on screen and at rest (a click settles the
    /// stretch without waiting for the input to time out). Returns whether anything changed.
    pub fn release(&mut self) -> bool {
        if let Phase::Held { overflow, .. } | Phase::Coasting { overflow, .. } = self.phase {
            self.phase = Phase::Releasing {
                from: stretch_for(overflow),
                speed: 0.0,
                elapsed: 0.0,
            };
            return true;
        }
        false
    }

    /// Drop the stretch at once.
    pub fn cancel(&mut self) {
        self.phase = Phase::Rest;
    }

    /// Step by `dt` seconds. Returns whether the stretch still needs frames.
    pub fn advance(&mut self, dt: f32) -> bool {
        match self.phase {
            Phase::Rest => {}
            Phase::Held {
                idle,
                overflow,
                gap,
                speed,
            } => {
                let idle = idle + dt;
                let hold = if gap > 0.0 {
                    (HOLD_PER_GAP * gap).clamp(MIN_HOLD_SECS, MAX_HOLD_SECS)
                } else {
                    FIRST_HOLD_SECS
                };
                self.phase = if idle < hold {
                    Phase::Held {
                        idle,
                        overflow,
                        gap,
                        speed,
                    }
                } else if speed > COAST_MIN_SPEED {
                    Phase::Coasting {
                        overflow,
                        speed: speed.min(MAX_COAST_SPEED).copysign(overflow),
                    }
                } else {
                    Phase::Releasing {
                        from: stretch_for(overflow),
                        speed: 0.0,
                        elapsed: 0.0,
                    }
                };
            }
            Phase::Coasting { overflow, speed } => {
                // Exact exponential decay: the distance covered in `dt` and the speed left.
                let decay = (-dt / COAST_DECAY_SECS).exp();
                let overflow = overflow + speed * COAST_DECAY_SECS * (1.0 - decay);
                let speed = speed * decay;
                self.phase = if speed.abs() > COAST_MIN_SPEED {
                    Phase::Coasting { overflow, speed }
                } else {
                    // Hand over to the spring at the speed the stretch itself moves with.
                    let x = overflow.abs();
                    let slope = RESISTANCE / (1.0 + RESISTANCE * x / MAX_STRETCH).powi(2);
                    Phase::Releasing {
                        from: stretch_for(overflow),
                        speed: (speed * slope).clamp(-MAX_RELEASE_SPEED, MAX_RELEASE_SPEED),
                        elapsed: 0.0,
                    }
                };
            }
            Phase::Releasing {
                from,
                speed,
                elapsed,
            } => {
                let elapsed = elapsed + dt;
                let settled = spring_back(from, speed, elapsed).abs() < REST_BELOW
                    && elapsed >= spring_peak_secs(from, speed);
                self.phase = if settled {
                    Phase::Rest
                } else {
                    Phase::Releasing {
                        from,
                        speed,
                        elapsed,
                    }
                };
            }
        }
        self.is_active()
    }
}

/// Which edges of a scroll container the content sits on. Both are false when nothing scrolls,
/// so a list that fits in its view does not stretch.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ScrollEdges {
    pub top: bool,
    pub bottom: bool,
}

impl ScrollEdges {
    /// From a GPUI scroll offset (`0` at the top, `-max` at the bottom) and the largest offset.
    pub fn from_offset(offset_y: f32, max_y: f32) -> Self {
        if max_y <= 0.5 {
            return Self::default();
        }
        Self {
            top: offset_y >= -0.5,
            bottom: offset_y <= -max_y + 0.5,
        }
    }

    /// The edges of a GPUI `ScrollHandle` (a div that scrolls and tracks its offset).
    pub fn of_handle(handle: &ScrollHandle) -> Self {
        Self::from_offset(
            f32::from(handle.offset().y),
            f32::from(handle.max_offset().y),
        )
    }
}

/// What the overscroll does with one vertical wheel step of `dy` pixels (positive scrolls up).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WheelRoute {
    /// The container scrolls normally.
    Pass,
    /// The step feeds the stretch and the container does not see it.
    Stretch,
    /// The edge is gone (the content changed): drop the stretch and scroll normally.
    Cancel,
}

/// Decide what a wheel step does, given the stretch on screen and the container's edges.
pub fn route_wheel(stretch: f32, dy: f32, edges: ScrollEdges) -> WheelRoute {
    if dy == 0.0 {
        return WheelRoute::Pass;
    }
    let on_edge = |towards: f32| {
        if towards > 0.0 {
            edges.top
        } else {
            edges.bottom
        }
    };
    if stretch != 0.0 {
        // The stretch owns the gesture: more input in the same direction pulls further, the
        // opposite direction relaxes it.
        if on_edge(stretch) {
            WheelRoute::Stretch
        } else {
            WheelRoute::Cancel
        }
    } else if on_edge(dy) {
        WheelRoute::Stretch
    } else {
        WheelRoute::Pass
    }
}

#[derive(Default)]
struct Shared {
    state: Overscroll,
    last_frame: Option<Instant>,
    enabled: bool,
}

/// The handle a view keeps for one scroll container. Cheap to clone; every clone is the same
/// stretch.
#[derive(Clone, Default)]
pub struct ElasticScroll(Rc<RefCell<Shared>>);

impl ElasticScroll {
    pub fn new() -> Self {
        Self::default()
    }

    /// The stretch to draw now, in pixels (positive moves the content down).
    pub fn stretch(&self) -> f32 {
        self.0.borrow().state.stretch()
    }

    /// Whether the content is stretched or springing back.
    pub fn is_active(&self) -> bool {
        self.0.borrow().state.is_active()
    }

    /// Call once per render of the owning view. Steps the animation by the time since the
    /// previous frame, asks GPUI for another frame while the stretch is moving (nothing runs
    /// when it is idle) and returns the stretch to draw. `enabled` is the "Elastic scrolling"
    /// setting; the effect is also off while GPUI's reduce-motion flag is set.
    pub fn frame(&self, enabled: bool, window: &Window, cx: &App) -> f32 {
        let on = enabled && !cx.reduce_motion();
        let mut shared = self.0.borrow_mut();
        shared.enabled = on;
        if !on {
            shared.state.cancel();
        }
        if !shared.state.is_active() {
            shared.last_frame = None;
            return 0.0;
        }
        let now = cx.background_executor().now();
        let dt = shared.last_frame.map_or(0.0, |t| {
            now.saturating_duration_since(t)
                .as_secs_f32()
                .min(MAX_FRAME_SECS)
        });
        shared.last_frame = Some(now);
        if shared.state.advance(dt) {
            window.request_animation_frame();
        } else {
            shared.last_frame = None;
        }
        shared.state.stretch()
    }
}

/// The invisible layer that feeds vertical wheel input into `elastic`. Add it as the first child
/// of the `relative()` box that holds the scroll container. `edges` says where the container's
/// scroll position is; it is called for every wheel step over the box.
///
/// Wheel steps past an edge stretch the content and are kept from the container; a step the other
/// way relaxes the stretch; any mouse press springs it back at once. Horizontal and modified
/// (shift, control, platform) wheel steps are left alone.
pub fn elastic_listener<F>(elastic: &ElasticScroll, edges: F) -> impl IntoElement + use<F>
where
    F: Fn() -> ScrollEdges + 'static,
{
    let elastic = elastic.clone();
    canvas(
        |bounds, window, _cx| window.insert_hitbox(bounds, HitboxBehavior::Normal),
        move |_bounds, hitbox, window, _cx| {
            let view = window.current_view();
            let wheel = elastic.clone();
            window.on_mouse_event(move |event: &ScrollEvent, phase, window, cx| {
                if phase != DispatchPhase::Capture || !hitbox.should_handle_scroll(window) {
                    return;
                }
                let mods = event.modifiers;
                if mods.shift || mods.control || mods.platform {
                    return;
                }
                let delta = event.delta.pixel_delta(window.line_height());
                if delta.y == px(0.) || delta.x.abs() > delta.y.abs() {
                    return;
                }
                let dy = f32::from(delta.y);
                let mut shared = wheel.0.borrow_mut();
                if !shared.enabled || cx.reduce_motion() {
                    return;
                }
                match route_wheel(shared.state.stretch(), dy, edges()) {
                    WheelRoute::Pass => {}
                    WheelRoute::Stretch => {
                        shared.state.push(dy);
                        drop(shared);
                        cx.stop_propagation();
                        cx.notify(view);
                    }
                    WheelRoute::Cancel => {
                        shared.state.cancel();
                        drop(shared);
                        cx.notify(view);
                    }
                }
            });
            let press = elastic.clone();
            window.on_mouse_event(move |_: &MouseDownEvent, phase, _window, cx| {
                if phase == DispatchPhase::Capture && press.0.borrow_mut().state.release() {
                    cx.notify(view);
                }
            });
        },
    )
    .absolute()
    .inset_0()
}

/// The moving layer: lays `child` over the whole parent box, shifted down by `stretch` pixels
/// (up when negative). The parent must be `relative()` and `overflow_hidden()`. Layout and the
/// child's own scroll offset are untouched, only where it is drawn changes.
pub fn stretch_layer(stretch: f32, child: impl IntoElement) -> Div {
    div()
        .absolute()
        .top(px(stretch))
        .left_0()
        .w_full()
        .h_full()
        .flex()
        .flex_col()
        .child(child)
}

/// A box that fills the space it is given, clips its content and shows `child` (a scroll
/// container that fills it) stretched by `stretch`. For containers that have no box of their
/// own to host [`elastic_listener`] and [`stretch_layer`].
pub fn elastic_viewport(
    elastic: &ElasticScroll,
    stretch: f32,
    edges: impl Fn() -> ScrollEdges + 'static,
    child: impl IntoElement,
) -> Div {
    div()
        .relative()
        .flex()
        .flex_col()
        .flex_1()
        .min_h_0()
        .w_full()
        .overflow_hidden()
        .child(elastic_listener(elastic, edges))
        .child(stretch_layer(stretch, child))
}

#[cfg(test)]
mod tests {
    use super::*;

    const FRAME: f32 = 1.0 / 60.0;

    #[test]
    fn stretch_grows_with_input_but_less_and_less() {
        let mut prev = 0.0;
        let mut prev_gain = f32::MAX;
        for i in 1..=200 {
            let overflow = i as f32 * 10.0;
            let s = stretch_for(overflow);
            assert!(s > prev, "monotonic at {overflow}: {s} <= {prev}");
            let gain = s - prev;
            assert!(gain < prev_gain, "resistance grows at {overflow}");
            prev = s;
            prev_gain = gain;
        }
    }

    #[test]
    fn stretch_is_capped_and_keeps_the_sign() {
        assert_eq!(stretch_for(0.0), 0.0);
        for x in [1.0, 50.0, 400.0, 1.0e4, 1.0e9, f32::MAX] {
            assert!(stretch_for(x) <= MAX_STRETCH, "{x}");
            assert!(stretch_for(x) > 0.0);
            assert_eq!(stretch_for(-x), -stretch_for(x));
        }
        // Reaches most of the cap with a long pull.
        assert!(stretch_for(5000.0) > MAX_STRETCH * 0.95);
        // The first pixels follow the finger fairly closely.
        assert!(stretch_for(10.0) > 4.0);
    }

    #[test]
    fn overflow_for_inverts_stretch_for() {
        for x in [1.0_f32, 7.0, 40.0, 130.0, 600.0] {
            let back = overflow_for(stretch_for(x));
            assert!((back - x).abs() / x < 1e-3, "{x} -> {back}");
            assert!((overflow_for(stretch_for(-x)) + x).abs() / x < 1e-3);
        }
        assert_eq!(overflow_for(0.0), 0.0);
        assert!(overflow_for(MAX_STRETCH * 2.0).is_finite());
    }

    #[test]
    fn spring_back_from_rest_never_overshoots_and_settles_in_a_quarter_second() {
        for from in [3.0_f32, 20.0, 80.0, -3.0, -80.0] {
            let mut prev = from;
            let mut t = 0.0;
            while t < 1.0 {
                t += FRAME / 4.0;
                let x = spring_back(from, 0.0, t);
                assert!(x.abs() <= prev.abs() + 1e-6, "monotonic at {t}");
                assert!(
                    x == 0.0 || x.signum() == from.signum(),
                    "overshoot at {t}: {x}"
                );
                prev = x;
            }
            assert!(spring_back(from, 0.0, 0.0) == from);
            // Starts at rest: the first step barely moves.
            assert!((from - spring_back(from, 0.0, 0.003)).abs() < from.abs() * 0.01);
            // Settled (under half a pixel) within a quarter of a second.
            assert!(spring_back(from, 0.0, 0.25).abs() < REST_BELOW, "{from}");
        }
    }

    #[test]
    fn release_speed_carries_the_stretch_further_the_faster_it_was() {
        let peak = |speed: f32| {
            (1..=60)
                .map(|i| spring_back(40.0, speed, i as f32 * FRAME / 4.0))
                .fold(40.0_f32, f32::max)
        };
        let (none, slow, fast) = (peak(0.0), peak(300.0), peak(2000.0));
        assert_eq!(none, 40.0, "at rest it only comes back");
        assert!(slow > none && fast > slow + 5.0, "{none} {slow} {fast}");
        assert!(fast < MAX_STRETCH);
        // Moving back already: it never crosses zero, even fast.
        for t in 1..=120 {
            assert!(spring_back(40.0, -2000.0, t as f32 / 240.0) >= 0.0);
            assert!(spring_back(-40.0, 2000.0, t as f32 / 240.0) <= 0.0);
        }
        // Even the fastest release settles within half a second.
        assert!(spring_back(MAX_STRETCH, MAX_RELEASE_SPEED, 0.5).abs() < REST_BELOW);
    }

    /// Feed `steps` wheel steps of `delta` with `gap` seconds between them, then run frames until
    /// the stretch is gone. Returns the stretch when the input stopped and after each frame.
    fn stream_then_settle(delta: f32, steps: usize, gap: f32) -> (f32, Vec<f32>) {
        let mut o = Overscroll::default();
        for i in 0..steps {
            if i > 0 {
                o.advance(gap);
            }
            o.push(delta);
        }
        let held = o.stretch();
        let mut seen = Vec::new();
        while o.advance(FRAME) {
            seen.push(o.stretch());
            assert!(seen.len() < 120, "never settled");
        }
        assert_eq!(o.stretch(), 0.0);
        (held, seen)
    }

    #[test]
    fn input_stretches_then_it_springs_back_to_zero() {
        let mut o = Overscroll::default();
        assert_eq!(o.stretch(), 0.0);
        assert!(!o.is_active());

        o.push(60.0);
        assert!(o.is_active());
        let held = o.stretch();
        assert!(held > 0.0 && held < MAX_STRETCH);

        // While input keeps arriving the stretch holds.
        for _ in 0..10 {
            o.advance(FRAME);
            o.push(1.0);
        }
        assert!(o.stretch() >= held);

        // Input stops: after any outward carry it only gets smaller, and it reaches zero.
        let (held, seen) = stream_then_settle(20.0, 6, FRAME);
        let top = seen.iter().position(|s| *s < seen[0] - 1e-4).unwrap_or(0);
        for w in seen[top..].windows(2) {
            assert!(w[1] <= w[0] + 1e-4, "grew while springing back: {w:?}");
        }
        assert!(seen.iter().all(|s| *s >= 0.0 && *s < MAX_STRETCH));
        assert!(seen.len() >= 6, "snapped back in {} frames", seen.len());
        assert!(held > 0.0);
    }

    #[test]
    fn fast_input_bounces_further_and_lets_go_sooner_than_slow_input() {
        let (fast_held, fast) = stream_then_settle(20.0, 6, 1.0 / 120.0);
        let (slow_held, slow) = stream_then_settle(20.0, 6, 0.07);
        assert!(
            (fast_held - slow_held).abs() < 1e-3,
            "same input, same stretch"
        );
        let extra = |held: f32, seen: &[f32]| seen.iter().fold(held, |m, s| m.max(*s)) - held;
        assert!(
            extra(fast_held, &fast) > 1.0,
            "a quick flick carries on outward"
        );
        assert!(
            extra(slow_held, &slow) < 0.2,
            "a slow push settles straight back"
        );

        // The pause before the return follows the pace of the input.
        let mut quick = Overscroll::default();
        let mut steady = Overscroll::default();
        for _ in 0..4 {
            quick.advance(1.0 / 120.0);
            quick.push(20.0);
            steady.advance(0.07);
            steady.push(20.0);
        }
        let (q, s) = (quick.stretch(), steady.stretch());
        // The first frame after the hold starts the spring-back; the next one moves it.
        for o in [&mut quick, &mut steady] {
            o.advance(0.04);
            o.advance(FRAME);
        }
        assert_ne!(quick.stretch(), q, "a fast stream lets go within 40 ms");
        assert_eq!(
            steady.stretch(),
            s,
            "slow clicks are not let go between clicks"
        );
    }

    #[test]
    fn a_pull_past_the_bottom_stretches_upwards_and_returns() {
        let mut o = Overscroll::default();
        o.push(-120.0);
        assert!(o.stretch() < 0.0);
        while o.advance(FRAME) {
            assert!(o.stretch() <= 0.0, "crossed to the other side");
        }
        assert_eq!(o.stretch(), 0.0);
    }

    #[test]
    fn input_during_the_spring_back_takes_over_from_where_it_is() {
        let mut o = Overscroll::default();
        o.push(200.0);
        o.advance(0.1); // the input timed out: springing back
        o.advance(0.05);
        let mid = o.stretch();
        assert!(mid > 0.0 && mid < stretch_for(200.0), "partway back: {mid}");
        o.push(5.0);
        assert!(
            o.stretch() > mid,
            "more input pulls from the current stretch"
        );
        assert!(o.stretch() < mid + 10.0, "no jump");
    }

    #[test]
    fn the_opposite_direction_relaxes_the_stretch_and_stops_at_zero() {
        let mut o = Overscroll::default();
        o.push(100.0);
        let full = o.stretch();
        o.push(-40.0);
        assert!(o.stretch() < full && o.stretch() > 0.0);
        o.push(-500.0);
        assert_eq!(o.stretch(), 0.0, "does not flip to the other side");
        assert!(!o.is_active());
    }

    #[test]
    fn release_starts_the_spring_back_without_waiting() {
        let mut o = Overscroll::default();
        assert!(!o.release(), "nothing to release at rest");
        o.push(80.0);
        let before = o.stretch();
        assert!(o.release());
        assert_eq!(o.stretch(), before, "no jump when releasing");
        assert!(!o.release(), "already releasing");
        o.advance(0.1);
        assert!(o.stretch() < before);
    }

    #[test]
    fn edges_follow_the_scroll_offset() {
        let top = ScrollEdges::from_offset(0.0, 500.0);
        assert!(top.top && !top.bottom);
        let mid = ScrollEdges::from_offset(-200.0, 500.0);
        assert!(!mid.top && !mid.bottom);
        let end = ScrollEdges::from_offset(-500.0, 500.0);
        assert!(!end.top && end.bottom);
        // Past the end by a frame's rounding still counts as the end.
        assert!(ScrollEdges::from_offset(-500.4, 500.0).bottom);
        // Nothing scrolls: nothing stretches.
        assert_eq!(ScrollEdges::from_offset(0.0, 0.0), ScrollEdges::default());
    }

    #[test]
    fn wheel_steps_route_by_edge_and_stretch() {
        let top = ScrollEdges {
            top: true,
            bottom: false,
        };
        let end = ScrollEdges {
            top: false,
            bottom: true,
        };
        let mid = ScrollEdges::default();

        // At rest: only a step past an edge is taken.
        assert_eq!(route_wheel(0.0, 30.0, top), WheelRoute::Stretch);
        assert_eq!(
            route_wheel(0.0, -30.0, top),
            WheelRoute::Pass,
            "scrolling away from the top"
        );
        assert_eq!(route_wheel(0.0, -30.0, end), WheelRoute::Stretch);
        assert_eq!(route_wheel(0.0, 30.0, end), WheelRoute::Pass);
        assert_eq!(route_wheel(0.0, 30.0, mid), WheelRoute::Pass);
        assert_eq!(route_wheel(0.0, 0.0, top), WheelRoute::Pass);

        // Stretched: both directions belong to the stretch while the edge is still there.
        assert_eq!(route_wheel(20.0, 30.0, top), WheelRoute::Stretch);
        assert_eq!(route_wheel(20.0, -30.0, top), WheelRoute::Stretch, "relax");
        assert_eq!(route_wheel(-20.0, 30.0, end), WheelRoute::Stretch, "relax");
        // The content changed under the stretch: let go and scroll.
        assert_eq!(route_wheel(20.0, 30.0, mid), WheelRoute::Cancel);
        assert_eq!(route_wheel(-20.0, -30.0, top), WheelRoute::Cancel);
    }
}
