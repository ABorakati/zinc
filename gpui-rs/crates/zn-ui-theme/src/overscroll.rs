//! Elastic ("rubber band") overscroll for scrolling views.
//!
//! Scrolling past the top or bottom of a list stretches the content a little, with growing
//! resistance, and springs back once the wheel or touchpad input stops.
//!
//! This is a port of Chromium's `ElasticOverscrollControllerBezier`, the controller Edge uses on
//! Windows (`third_party/blink/renderer/platform/widget/input/elastic_overscroll_controller_bezier.cc`):
//! * stretch: `tanh(2 * overscroll / bounds) * 0.1 * bounds` (`StretchAmountForAccumulatedOverscroll`,
//!   `kOverscrollBoundaryMultiplier` = 0.1); the actual viewport height sets the boundary,
//!   with 800 px used as the default before its size is known;
//! * bounce forward when input has speed at the moment it lets go (or momentum runs into the
//!   edge): it carries on outward by `35 * sqrt(v)` px, v in px/ms (`kOverbounceDistanceMultiplier`),
//!   for `min(150 ms, 2.5 ms/px * that)` (`kOverbounceMaxDurationMilliseconds`,
//!   `kOverbounceMillisecondsPerPixel`) along the cubic bezier (0.25, 1, 0.99, 1)
//!   (`kBounceForwards*`); speeds under 200 px/s are ignored
//!   (`kIgnoreForwardBounceVelocityThreshold`);
//! * bounce back from there to rest in `min(300 ms, 15 ms/px * distance)`
//!   (`kBounceBackMaxDurationMilliseconds`, `kBounceBackMillisecondsPerPixel`) along the cubic
//!   bezier (0.05, 0.7, 0.25, 1) (`kBounceBackwards*`). Both curves have their first control
//!   point scaled by the initial velocity as in `InitialVelocityBasedBezierCurve`.
//!
//! So a return takes 300 ms at most, 450 ms when it bounces forward first.
//!
//! A touchpad reports its gesture's phases (on Windows through DirectManipulation, as Edge reads
//! them): while the fingers are down the stretch follows them and holds, however slowly they
//! move; when they lift the return starts at once; and the platform's momentum that follows is
//! not fed in as more pulling. Momentum that runs into an edge bounces once with its own speed
//! and the rest of that momentum is absorbed. A notched mouse wheel (`ScrollDelta::Lines`) sends
//! no phases and Chromium shows no overscroll for it, so it is left to the scroll container; a
//! precise pixel step without phases holds for at most 60 ms before the return.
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
    canvas, div, px, App, DispatchPhase, Div, HitboxBehavior, IntoElement, ListState, Modifiers,
    MouseDownEvent, ParentElement, ScrollDelta, ScrollEvent, ScrollHandle, Styled, TouchPhase,
    Window,
};
use web_time::Instant;

/// The most the content can be stretched in a default-size scroller, in pixels: Chromium's 10% of
/// the scroller's height, for [`SCROLL_BOUNDS`] pixels. A real container uses 10% of its own
/// height (see [`Overscroll::set_bounds`]); the stretch approaches the limit without reaching it.
pub const MAX_STRETCH: f32 = 80.0;

/// The scroller height [`MAX_STRETCH`] and the free functions [`stretch_for`] and
/// [`overflow_for`] assume (`MAX_STRETCH` is a tenth of it).
const SCROLL_BOUNDS: f32 = MAX_STRETCH / 0.1;

/// `kBounceBackMaxDurationMilliseconds`.
const BOUNCE_BACK_MAX_MS: f32 = 300.0;
/// `kBounceBackMillisecondsPerPixel`.
const BOUNCE_BACK_MS_PER_PX: f32 = 15.0;
/// `kIgnoreForwardBounceVelocityThreshold`, pixels per second.
const IGNORE_FORWARD_BOUNCE_SPEED: f32 = 200.0;
/// `kOverbounceMaxDurationMilliseconds`.
const OVERBOUNCE_MAX_MS: f32 = 150.0;
/// `kOverbounceMillisecondsPerPixel`.
const OVERBOUNCE_MS_PER_PX: f32 = 2.5;
/// `kOverbounceDistanceMultiplier`.
const OVERBOUNCE_DISTANCE_MULTIPLIER: f32 = 35.0;
/// `kBounceForwardsX1`, `Y1`, `X2`, `Y2`.
const BOUNCE_FORWARDS: [f64; 4] = [0.25, 1.0, 0.99, 1.0];
/// `kBounceBackwardsX1`, `Y1`, `X2`, `Y2`.
const BOUNCE_BACKWARDS: [f64; 4] = [0.05, 0.7, 0.25, 1.0];

/// How long a stretch from a single wheel step holds before it returns.
const FIRST_HOLD_SECS: f32 = 0.05;
/// After several steps the hold is this many times the time between them, kept within
/// [`MIN_HOLD_SECS`, `MAX_HOLD_SECS`]: input that stops is noticed quickly, without letting go
/// between the steps of a slow stream.
const HOLD_PER_GAP: f32 = 1.5;
const MIN_HOLD_SECS: f32 = 0.03;
const MAX_HOLD_SECS: f32 = 0.06;
/// Safety ceiling for a pinned touchpad stretch with zero incoming scroll steps so a dropped
/// `TouchPhase::Ended` from the OS can never leave elastic overscroll wedged indefinitely.
const MAX_PINNED_HOLD_SECS: f32 = 4.0;
/// Steps closer together than this arrived in the same burst: they add to the stretch but say
/// nothing about speed.
const MIN_STEP_SECS: f32 = 1.0 / 240.0;
/// The input's speed counts at the moment it lets go only if its last step is this recent.
const LIFT_SPEED_MAX_IDLE_SECS: f32 = 0.05;
/// Momentum steps come every frame; a pause longer than this means the momentum is over even if
/// the platform never said so (a later wheel step is ordinary input again).
const MOMENTUM_GAP_SECS: f32 = 0.15;
/// Consecutive non-increasing wheel steps in a phaseless stream (browsers emit only
/// `TouchPhase::Moved`) needed before treating the stream as OS/browser inertial momentum.
const PHASELESS_DECAY_STEPS: u8 = 3;
/// Minimum number of strict decreases within those steps so flat constant-delta streams followed
/// by one smaller step never trip the detector.
const PHASELESS_STRICT_DROPS: u8 = 2;
/// A phaseless stream must drop to at most this fraction of its peak delta before it counts as
/// inertial decay (so steady dragging never trips the detector).
const PHASELESS_DECAY_RATIO: f32 = 0.85;
/// Same drop threshold in px/s for frame-coalesced browser wheel streams whose `dt` jitters.
const PHASELESS_DECAY_RATE_RATIO: f32 = 0.80;

/// Displayed stretch for a raw `overflow` of input past the edge in a scroller `bounds` pixels
/// high: Chromium's `StretchAmountForAccumulatedOverscroll`, `tanh(2 x / bounds) * 0.1 * bounds`.
/// Odd (the sign is kept), strictly increasing, flatter the further it goes and never above
/// a tenth of `bounds`.
fn stretch_in(overflow: f32, bounds: f32) -> f32 {
    0.1 * bounds * (2.0 * overflow / bounds).tanh()
}

/// The raw overflow that [`stretch_in`] turns into `stretch` (Chromium's
/// `AccumulatedOverscrollForStretchAmount`, the atanh inverse).
fn overflow_in(stretch: f32, bounds: f32) -> f32 {
    let ratio = (stretch / (0.1 * bounds)).clamp(-0.999, 0.999);
    ratio.atanh() / 2.0 * bounds
}

/// [`stretch_in`] for a scroller [`SCROLL_BOUNDS`] high.
pub fn stretch_for(overflow: f32) -> f32 {
    stretch_in(overflow, SCROLL_BOUNDS)
}

/// [`overflow_in`] for a scroller [`SCROLL_BOUNDS`] high.
pub fn overflow_for(stretch: f32) -> f32 {
    overflow_in(stretch, SCROLL_BOUNDS)
}

/// `gfx::CubicBezier`: the curve from (0, 0) to (1, 1) with two control points, solved for y at
/// a given x.
#[derive(Clone, Copy, Debug, PartialEq)]
struct CubicBezier {
    ax: f64,
    bx: f64,
    cx: f64,
    ay: f64,
    by: f64,
    cy: f64,
}

impl CubicBezier {
    fn new(x1: f64, y1: f64, x2: f64, y2: f64) -> Self {
        let cx = 3.0 * x1;
        let bx = 3.0 * (x2 - x1) - cx;
        let cy = 3.0 * y1;
        let by = 3.0 * (y2 - y1) - cy;
        Self {
            ax: 1.0 - cx - bx,
            bx,
            cx,
            ay: 1.0 - cy - by,
            by,
            cy,
        }
    }

    /// Chromium's `InitialVelocityBasedBezierCurve`: the first control point is pulled under the
    /// line y = velocity * x, `velocity` in px/ms.
    fn with_velocity(velocity: f64, [x1, y1, x2, y2]: [f64; 4]) -> Self {
        let velocity = velocity.abs();
        let (mut x, mut y) = (x1, y1);
        if x1 * velocity < y1 {
            y = x1 * velocity;
        } else {
            x = y1 / velocity;
        }
        Self::new(x, y, x2, y2)
    }

    fn sample_x(&self, t: f64) -> f64 {
        ((self.ax * t + self.bx) * t + self.cx) * t
    }

    fn sample_y(&self, t: f64) -> f64 {
        ((self.ay * t + self.by) * t + self.cy) * t
    }

    fn sample_dx(&self, t: f64) -> f64 {
        (3.0 * self.ax * t + 2.0 * self.bx) * t + self.cx
    }

    /// y at `x` (0 to 1): Newton's method, then bisection if it does not converge.
    fn solve(&self, x: f64) -> f64 {
        const EPSILON: f64 = 1e-7;
        let x = x.clamp(0.0, 1.0);
        let mut t = x;
        for _ in 0..8 {
            let err = self.sample_x(t) - x;
            if err.abs() < EPSILON {
                return self.sample_y(t);
            }
            let slope = self.sample_dx(t);
            if slope.abs() < 1e-6 {
                break;
            }
            t -= err / slope;
        }
        let (mut lo, mut hi) = (0.0_f64, 1.0_f64);
        t = x;
        while hi - lo > 1e-9 {
            let v = self.sample_x(t);
            if (v - x).abs() < EPSILON {
                break;
            }
            if x > v {
                lo = t;
            } else {
                hi = t;
            }
            t = 0.5 * (lo + hi);
        }
        self.sample_y(t)
    }
}

/// One bounce, as Chromium's `BezierOverscrollEntry`: forward from `initial` to `distance`, then
/// back to zero. Stretches are signed; times are seconds.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Bounce {
    initial: f32,
    distance: f32,
    /// The speed the bounce starts with, px/ms (zero when it was too slow to count).
    velocity: f32,
    forwards: f32,
    backwards: f32,
    elapsed: f32,
}

impl Bounce {
    /// `DidEnterMomentumAnimatedState`: a bounce from the stretch `initial`, for input that lets
    /// go at `speed` px/s outward in direction `dir` (used when there is no stretch yet), with
    /// the stretch limited to `boundary` pixels.
    fn new(initial: f32, dir: f32, speed: f32, boundary: f32) -> Self {
        let velocity = if speed.abs() > IGNORE_FORWARD_BOUNCE_SPEED {
            speed.abs() / 1000.0
        } else {
            0.0
        };
        let delta = OVERBOUNCE_DISTANCE_MULTIPLIER * velocity.sqrt();
        let distance = boundary.min(initial.abs() + delta);
        let distance = if initial == 0.0 {
            distance.copysign(dir)
        } else {
            distance.copysign(initial)
        };
        Self {
            initial,
            distance,
            velocity,
            forwards: OVERBOUNCE_MAX_MS.min(OVERBOUNCE_MS_PER_PX * delta) / 1000.0,
            backwards: BOUNCE_BACK_MAX_MS.min(BOUNCE_BACK_MS_PER_PX * distance.abs()) / 1000.0,
            elapsed: 0.0,
        }
    }

    fn stretch(&self) -> f32 {
        let velocity = f64::from(self.velocity);
        if self.elapsed < self.forwards {
            let curve = CubicBezier::with_velocity(velocity, BOUNCE_FORWARDS);
            let p = curve.solve(f64::from(self.elapsed / self.forwards)) as f32;
            return self.initial * (1.0 - p) + self.distance * p;
        }
        let t = self.elapsed - self.forwards;
        if t < self.backwards {
            let curve = CubicBezier::with_velocity(velocity, BOUNCE_BACKWARDS);
            let p = curve.solve(f64::from(t / self.backwards)) as f32;
            return self.distance * (1.0 - p);
        }
        0.0
    }

    fn is_over(&self) -> bool {
        self.elapsed >= self.forwards + self.backwards
    }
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
        /// Average raw speed of the input, pixels per second (positive is outward).
        speed: f32,
        /// Fingers are on the touchpad: hold until they lift, however long the pause.
        pinned: bool,
    },
    /// The stretch bounces forward (maybe) and back to rest.
    Bounce(Bounce),
}

/// The overscroll physics for one scroll container. Positive stretch is content pulled down
/// (scrolled past the top), negative is content pushed up (scrolled past the bottom).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Overscroll {
    phase: Phase,
    /// Height of the scroller, pixels: its tenth is the most the content stretches.
    bounds: f32,
}

impl Default for Overscroll {
    fn default() -> Self {
        Self {
            phase: Phase::Rest,
            bounds: SCROLL_BOUNDS,
        }
    }
}

impl Overscroll {
    /// Use `height`, the scroller's actual height in pixels, for the stretch limit (Chromium's
    /// `OverscrollBoundary`, 10% of it) and curve. Ignored while a stretch is on screen, so the
    /// content does not jump when the window is resized mid-gesture.
    pub fn set_bounds(&mut self, height: f32) {
        if !self.is_active() && height >= 1.0 && height.is_finite() {
            self.bounds = height;
        }
    }

    fn stretch_at(&self, overflow: f32) -> f32 {
        stretch_in(overflow, self.bounds)
    }

    fn overflow_at(&self, stretch: f32) -> f32 {
        overflow_in(stretch, self.bounds)
    }

    /// The stretch to draw now, in pixels.
    pub fn stretch(&self) -> f32 {
        match self.phase {
            Phase::Rest => 0.0,
            Phase::Held { overflow, .. } => self.stretch_at(overflow),
            Phase::Bounce(bounce) => bounce.stretch(),
        }
    }

    /// Whether there is anything to animate or to hold.
    pub fn is_active(&self) -> bool {
        self.phase != Phase::Rest
    }

    /// Whether the stretch is currently running its Bezier bounce animation.
    pub fn is_bouncing(&self) -> bool {
        matches!(self.phase, Phase::Bounce(_))
    }

    /// Move the raw overflow by `delta` (same sign as the stretch pulls further, opposite sign
    /// relaxes it). Starts a stretch from rest, and takes over a bounce in progress. The stretch
    /// ends at rest when `delta` brings it back to zero. The time since the previous step gives
    /// the input's speed, which decides whether the bounce goes forward first.
    pub fn push(&mut self, delta: f32) {
        self.push_with(delta, false);
    }

    /// [`Self::push`] for a touchpad step with the fingers down: the stretch holds until
    /// [`Self::lift`] (the fingers lift), not after a pause in the input.
    pub fn push_pinned(&mut self, delta: f32) {
        self.push_with(delta, true);
    }

    /// Momentum that runs into the edge at `speed` raw pixels per second: the content bounces
    /// forward from `delta` past the edge by the speed's share, then back to rest.
    pub fn bounce(&mut self, delta: f32, speed: f32) {
        let current = match self.phase {
            Phase::Rest => 0.0,
            Phase::Held { overflow, .. } => overflow,
            Phase::Bounce(_) => self.overflow_at(self.stretch()),
        };
        let overflow = current + delta;
        if overflow == 0.0 {
            self.phase = Phase::Rest;
            return;
        }
        self.start_bounce(self.stretch_at(overflow), overflow, speed.abs());
    }

    fn start_bounce(&mut self, initial: f32, dir: f32, speed: f32) {
        let bounce = Bounce::new(initial, dir, speed, 0.1 * self.bounds);
        self.phase = if bounce.distance == 0.0 {
            Phase::Rest
        } else {
            Phase::Bounce(bounce)
        };
    }

    fn push_with(&mut self, delta: f32, pinned: bool) {
        let (current, mut gap, mut speed, idle) = match self.phase {
            Phase::Rest => (0.0, 0.0, 0.0, 0.0),
            Phase::Held {
                idle,
                overflow,
                gap,
                speed,
                ..
            } => (overflow, gap, speed, idle),
            Phase::Bounce(_) => (self.overflow_at(self.stretch()), 0.0, 0.0, 0.0),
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
            pinned,
        };
    }

    /// The input lets go (the fingers lift): start the return now from the stretch on screen,
    /// bouncing forward first by the input's last speed if it was fast. Returns whether anything
    /// changed.
    pub fn lift(&mut self) -> bool {
        if let Phase::Held {
            overflow,
            idle,
            speed,
            ..
        } = self.phase
        {
            let speed = if idle <= LIFT_SPEED_MAX_IDLE_SECS {
                speed.max(0.0)
            } else {
                0.0
            };
            self.start_bounce(self.stretch_at(overflow), overflow, speed);
            return true;
        }
        false
    }

    /// Start the return now, at rest, from the stretch on screen (a click settles the stretch
    /// without waiting for the input to time out). Returns whether anything changed.
    pub fn release(&mut self) -> bool {
        if let Phase::Held { overflow, .. } = self.phase {
            self.start_bounce(self.stretch_at(overflow), overflow, 0.0);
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
                pinned,
            } => {
                let idle = idle + dt;
                let hold = if pinned {
                    MAX_PINNED_HOLD_SECS
                } else if gap > 0.0 {
                    (HOLD_PER_GAP * gap).clamp(MIN_HOLD_SECS, MAX_HOLD_SECS)
                } else {
                    FIRST_HOLD_SECS
                };
                if idle < hold {
                    self.phase = Phase::Held {
                        idle,
                        overflow,
                        gap,
                        speed,
                        pinned,
                    };
                } else {
                    let excess = idle - hold;
                    self.start_bounce(self.stretch_at(overflow), overflow, speed.max(0.0));
                    if let Phase::Bounce(mut bounce) = self.phase {
                        bounce.elapsed += excess;
                        self.phase = if bounce.is_over() {
                            Phase::Rest
                        } else {
                            Phase::Bounce(bounce)
                        };
                    }
                }
            }
            Phase::Bounce(mut bounce) => {
                bounce.elapsed += dt;
                self.phase = if bounce.is_over() {
                    Phase::Rest
                } else {
                    Phase::Bounce(bounce)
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

    /// The edges of a GPUI `list` (virtualised rows). Heights of rows never drawn are unknown
    /// and count as zero, so the top is read from the first row on screen, not from pixels.
    pub fn of_list(list: &ListState) -> Self {
        let max_y = f32::from(list.max_offset_for_scrollbar().y);
        let offset_y = f32::from(list.scroll_px_offset_for_scrollbar().y);
        let first = list.logical_scroll_top();
        let mut edges = Self::from_offset(offset_y, max_y);
        edges.top = max_y > 0.5 && first.item_ix == 0 && f32::from(first.offset_in_item) <= 0.5;
        edges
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

/// How momentum was detected for the current gesture.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum MomentumKind {
    #[default]
    None,
    /// Reported explicitly by the platform via `TouchPhase::Ended` after `Started`.
    Phased,
    /// Inferred from monotonic inertial decay in a phaseless wheel stream (e.g. browser WASM).
    Phaseless,
}

impl MomentumKind {
    fn is_active(self) -> bool {
        self != Self::None
    }
}

/// Decay tracker for phaseless `TouchPhase::Moved` wheel streams (browsers do not expose
/// touchpad lift phases on DOM `wheel` events, so inertial momentum arrives as decaying `Moved`
/// steps for ~1 s after the fingers lift).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
struct PhaselessTrack {
    sign: f32,
    peak_abs: f32,
    peak_rate: f32,
    prev_abs: f32,
    prev_rate: f32,
    decay_steps: u8,
    strict_drops: u8,
}

/// What the touchpad gesture's phases say so far (see the module notes).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
struct Gesture {
    /// Fingers are on the touchpad: a `Started` arrived and no `Ended` since.
    fingers: bool,
    /// The fingers lifted (or inertial decay was detected) and momentum steps are arriving.
    momentum: MomentumKind,
    /// This momentum already bounced off the edge; the rest of it is absorbed.
    spent: bool,
    /// When the previous step arrived, in seconds on the caller's clock.
    last: Option<f32>,
    /// Tracks monotonic decay when the platform only emits `TouchPhase::Moved`.
    phaseless: PhaselessTrack,
}

/// Whether a scroll step was taken by the overscroll or left to the scroll container.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StepResult {
    /// The container scrolls as usual.
    Pass,
    /// The overscroll took the step (the container must not scroll); redraw.
    Handled,
    /// The stretch was dropped (the edge is gone): redraw, and the container scrolls as usual.
    Dropped,
}

/// The overscroll physics plus the gesture it is in: turns scroll steps into stretch.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct ElasticInput {
    state: Overscroll,
    gesture: Gesture,
}

impl ElasticInput {
    /// The physics.
    pub fn state(&self) -> &Overscroll {
        &self.state
    }

    /// The physics, to step or settle.
    pub fn state_mut(&mut self) -> &mut Overscroll {
        &mut self.state
    }

    /// Immediately drop any active stretch and reset gesture/momentum tracking, keeping the
    /// configured scroller bounds.
    pub fn reset(&mut self) {
        self.state.cancel();
        self.gesture = Gesture::default();
    }

    /// One vertical scroll step of `dy` pixels (positive scrolls up) in `phase`, at `now` seconds
    /// on any steady clock, with the container on `edges`. A mouse wheel reports every step as
    /// `Moved`; a touchpad brackets the fingers' part with `Started` / `Ended` and sends its
    /// momentum after that as more `Moved` steps (macOS, and Windows' DirectManipulation).
    pub fn step(&mut self, dy: f32, phase: TouchPhase, now: f32, edges: ScrollEdges) -> StepResult {
        let g = &mut self.gesture;
        let gap = g.last.map(|t| now - t);
        g.last = Some(now);
        if g.momentum.is_active() && gap.is_some_and(|gap| gap > MOMENTUM_GAP_SECS) {
            g.momentum = MomentumKind::None;
            g.spent = false;
        }
        match phase {
            TouchPhase::Started => {
                *g = Gesture {
                    fingers: true,
                    last: g.last,
                    ..Gesture::default()
                };
            }
            TouchPhase::Ended | TouchPhase::Cancelled => {
                g.phaseless = PhaselessTrack::default();
                if g.fingers {
                    // The fingers lifted: spring back now, as Edge does, whatever comes next.
                    g.fingers = false;
                    g.momentum = MomentumKind::Phased;
                    // Momentum after a lift that left a stretch belongs to that stretch's bounce.
                    g.spent = self.state.lift();
                    if g.spent && dy == 0.0 {
                        return StepResult::Handled;
                    }
                } else {
                    // The platform's momentum ran out.
                    g.momentum = MomentumKind::None;
                    g.spent = false;
                }
            }
            TouchPhase::Moved => {
                // Platforms with real touch phases (`fingers == true` or `MomentumKind::Phased`)
                // already tell us when fingers lift. For phaseless streams (browser DOM `wheel`),
                // detect the smooth inertial decay tail so the stretch springs back promptly
                // instead of hanging until browser momentum dies out.
                if !g.fingers && g.momentum != MomentumKind::Phased && dy != 0.0 {
                    let abs_dy = dy.abs();
                    let sign = dy.signum();
                    let dt = gap.unwrap_or(0.0);
                    let fresh =
                        gap.is_none_or(|gap| gap > MOMENTUM_GAP_SECS) || g.phaseless.sign != sign;
                    if fresh {
                        g.momentum = MomentumKind::None;
                        g.spent = false;
                        g.phaseless = PhaselessTrack {
                            sign,
                            peak_abs: abs_dy,
                            peak_rate: 0.0,
                            prev_abs: abs_dy,
                            prev_rate: 0.0,
                            decay_steps: 0,
                            strict_drops: 0,
                        };
                    } else if dt >= MIN_STEP_SECS {
                        let rate = abs_dy / dt;
                        if g.momentum == MomentumKind::Phaseless {
                            // Inertia never accelerates: a sharp rise in both delta and speed
                            // means the user started a fresh swipe.
                            let jumped_abs = abs_dy > g.phaseless.prev_abs * 1.5 + 3.0;
                            let jumped_rate = g.phaseless.prev_rate == 0.0
                                || rate > g.phaseless.prev_rate * 1.5 + 100.0;
                            if jumped_abs && jumped_rate {
                                g.momentum = MomentumKind::None;
                                g.spent = false;
                                g.phaseless = PhaselessTrack {
                                    sign,
                                    peak_abs: abs_dy,
                                    peak_rate: rate,
                                    prev_abs: abs_dy,
                                    prev_rate: rate,
                                    decay_steps: 0,
                                    strict_drops: 0,
                                };
                            } else {
                                g.phaseless.prev_abs = abs_dy;
                                g.phaseless.prev_rate = rate;
                            }
                        } else {
                            let strictly_dropped_abs = abs_dy < g.phaseless.prev_abs - 0.25;
                            let strictly_dropped_rate =
                                g.phaseless.prev_rate > 0.0 && rate < g.phaseless.prev_rate * 0.95;
                            let strictly_dropped = strictly_dropped_abs || strictly_dropped_rate;
                            let non_increasing = abs_dy <= g.phaseless.prev_abs + 0.5
                                || (g.phaseless.prev_rate > 0.0
                                    && rate <= g.phaseless.prev_rate * 1.05);
                            if strictly_dropped {
                                g.phaseless.decay_steps = g.phaseless.decay_steps.saturating_add(1);
                                g.phaseless.strict_drops =
                                    g.phaseless.strict_drops.saturating_add(1);
                            } else if g.phaseless.decay_steps > 0 && non_increasing {
                                // Quantized integer wheel tails (e.g. 8, 8, 6 or 2, 2, 1) can
                                // repeat a value once decay has already begun.
                                g.phaseless.decay_steps = g.phaseless.decay_steps.saturating_add(1);
                            } else if !non_increasing {
                                g.phaseless.decay_steps = 0;
                                g.phaseless.strict_drops = 0;
                                g.phaseless.peak_abs = abs_dy;
                                g.phaseless.peak_rate = rate;
                            }
                            if g.phaseless.decay_steps >= PHASELESS_DECAY_STEPS
                                && g.phaseless.strict_drops >= PHASELESS_STRICT_DROPS
                            {
                                let dropped_abs =
                                    abs_dy < g.phaseless.peak_abs * PHASELESS_DECAY_RATIO;
                                let dropped_rate = g.phaseless.peak_rate > 0.0
                                    && rate < g.phaseless.peak_rate * PHASELESS_DECAY_RATE_RATIO;
                                if dropped_abs || dropped_rate {
                                    g.momentum = MomentumKind::Phaseless;
                                    g.spent = self.state.lift();
                                }
                            }
                            if g.phaseless.peak_rate == 0.0 {
                                g.phaseless.peak_rate = rate;
                            }
                            g.phaseless.prev_abs = abs_dy;
                            g.phaseless.prev_rate = rate;
                        }
                    } else {
                        g.phaseless.peak_abs = g.phaseless.peak_abs.max(abs_dy);
                        g.phaseless.prev_abs = abs_dy;
                    }
                }
            }
        }
        if dy == 0.0 {
            return StepResult::Pass;
        }
        match route_wheel(self.state.stretch(), dy, edges) {
            WheelRoute::Pass => StepResult::Pass,
            WheelRoute::Cancel => {
                self.state.cancel();
                StepResult::Dropped
            }
            WheelRoute::Stretch => {
                let g = &mut self.gesture;
                let stretch = self.state.stretch();
                let outward = stretch == 0.0 || dy.signum() == stretch.signum();
                if g.momentum.is_active() && outward {
                    if !g.spent {
                        g.spent = true;
                        let speed = gap.map_or(0.0, |gap| dy.abs() / gap.max(MIN_STEP_SECS));
                        self.state.bounce(dy, speed);
                    }
                } else if g.fingers {
                    self.state.push_pinned(dy);
                } else {
                    self.state.push(dy);
                }
                StepResult::Handled
            }
        }
    }
}

#[derive(Default)]
struct Shared {
    input: ElasticInput,
    last_frame: Option<Instant>,
    enabled: bool,
    /// The clock `ElasticInput::step` is given times on.
    epoch: Option<Instant>,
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
        self.0.borrow().input.state().stretch()
    }

    /// Whether the content is stretched or springing back.
    pub fn is_active(&self) -> bool {
        self.0.borrow().input.state().is_active()
    }

    /// Immediately cancel any active stretch or bounce and reset gesture tracking.
    /// Call on programmatic scroll jumps, zoom changes, or mode switches.
    pub fn reset(&self) {
        let mut shared = self.0.borrow_mut();
        shared.input.reset();
        shared.last_frame = None;
    }

    /// Trigger a one-shot edge bounce when synthesized kinetic scroll momentum hits a boundary.
    pub fn bounce_from_momentum(&self, delta: f32, speed: f32) {
        let mut shared = self.0.borrow_mut();
        if !shared.enabled || delta == 0.0 || !delta.is_finite() || !speed.is_finite() {
            return;
        }
        shared.input.state_mut().bounce(delta, speed);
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
            shared.input.state_mut().cancel();
        }
        if !shared.input.state().is_active() {
            shared.last_frame = None;
            return 0.0;
        }
        let now = cx.background_executor().now();
        let raw_dt = shared
            .last_frame
            .map_or(0.0, |t| now.saturating_duration_since(t).as_secs_f32());
        shared.last_frame = Some(now);
        // While waiting for the next wheel step, cap dt to MAX_HOLD_SECS so a single stall can
        // still transition cleanly without skipping ahead; once bouncing back, advance by real
        // wall-clock time so slow WASM/WebGL frames never run the 300 ms return in slow motion.
        let dt = if shared.input.state().is_bouncing() {
            raw_dt
        } else {
            raw_dt.min(MAX_HOLD_SECS)
        };
        if shared.input.state_mut().advance(dt) {
            window.request_animation_frame();
        } else {
            shared.last_frame = None;
        }
        shared.input.state().stretch()
    }
}

/// Whether a scroll step is touchpad-like input the overscroll follows: exact pixel deltas.
/// Chromium sends a notched mouse wheel (`ScrollDelta::Lines`) no gesture phases and shows no
/// overscroll for it.
fn follows_scroll(delta: &ScrollDelta) -> bool {
    delta.precise()
}

/// Wheel steps with modifier keys (such as Ctrl/Cmd+wheel zoom, Shift horizontal scroll, or
/// Alt+wheel shortcuts) never trigger vertical elastic overscroll.
fn ignores_modifiers(mods: Modifiers) -> bool {
    mods.shift || mods.control || mods.platform || mods.alt
}

/// The invisible layer that feeds vertical wheel input into `elastic`. Add it as the first child
/// of the `relative()` box that holds the scroll container. `edges` says where the container's
/// scroll position is; it is called for every wheel step over the box.
///
/// Wheel steps past an edge stretch the content and are kept from the container; a step the other
/// way relaxes the stretch; any mouse press springs it back at once. Touchpad phases are followed
/// as [`ElasticInput::step`] describes. Horizontal and modified (shift, control, platform, alt)
/// wheel steps are left alone.
pub fn elastic_listener<F>(elastic: &ElasticScroll, edges: F) -> impl IntoElement + use<F>
where
    F: Fn() -> ScrollEdges + 'static,
{
    let elastic = elastic.clone();
    canvas(
        |bounds, window, _cx| window.insert_hitbox(bounds, HitboxBehavior::Normal),
        move |bounds, hitbox, window, _cx| {
            let view = window.current_view();
            let height = f32::from(bounds.size.height);
            let wheel = elastic.clone();
            window.on_mouse_event(move |event: &ScrollEvent, phase, window, cx| {
                if phase != DispatchPhase::Capture || !hitbox.should_handle_scroll(window) {
                    return;
                }
                if ignores_modifiers(event.modifiers) {
                    return;
                }
                let delta = event.delta.pixel_delta(window.line_height());
                if delta.y != px(0.) || delta.x != px(0.) {
                    crate::glass::notify_scroll_activity();
                }
                // A phase change (the fingers lifting) arrives as a step with no movement.
                let ends = matches!(event.touch_phase, TouchPhase::Ended | TouchPhase::Cancelled);
                if !follows_scroll(&event.delta)
                    || (delta.y == px(0.) && !ends)
                    || delta.x.abs() > delta.y.abs()
                {
                    return;
                }
                let dy = f32::from(delta.y);
                let mut shared = wheel.0.borrow_mut();
                if !shared.enabled || cx.reduce_motion() {
                    return;
                }
                let now = cx.background_executor().now();
                let epoch = *shared.epoch.get_or_insert(now);
                let secs = now.saturating_duration_since(epoch).as_secs_f32();
                shared.input.state_mut().set_bounds(height);
                let result = shared.input.step(dy, event.touch_phase, secs, edges());
                drop(shared);
                match result {
                    StepResult::Pass => {}
                    StepResult::Handled => {
                        cx.stop_propagation();
                        cx.notify(view);
                    }
                    StepResult::Dropped => cx.notify(view),
                }
            });
            let press = elastic.clone();
            window.on_mouse_event(move |_: &MouseDownEvent, phase, _window, cx| {
                if phase == DispatchPhase::Capture
                    && press.0.borrow_mut().input.state_mut().release()
                {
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

    const TOP: ScrollEdges = ScrollEdges {
        top: true,
        bottom: false,
    };

    /// Steps `input` for `secs` of frames; returns the largest stretch seen.
    fn run_frames(input: &mut ElasticInput, secs: f32) -> f32 {
        let mut most = input.state().stretch().abs();
        let mut t = 0.0;
        while t < secs {
            input.state_mut().advance(FRAME);
            most = most.max(input.state().stretch().abs());
            t += FRAME;
        }
        most
    }

    #[test]
    fn a_touchpad_stretch_holds_while_the_fingers_rest_and_springs_back_when_they_lift() {
        let mut input = ElasticInput::default();
        let mut now = 0.0;
        assert_eq!(
            input.step(4.0, TouchPhase::Started, now, TOP),
            StepResult::Handled
        );
        for _ in 0..20 {
            now += 0.008;
            input.step(4.0, TouchPhase::Moved, now, TOP);
        }
        let held = input.state().stretch();
        assert!(held > 10.0, "{held}");
        // Fingers resting on the pad: no steps for two seconds, the stretch stays.
        run_frames(&mut input, 2.0);
        assert_eq!(input.state().stretch(), held);
        // They lift: back to rest within a quarter of a second.
        now += 2.0;
        assert_eq!(
            input.step(0.0, TouchPhase::Ended, now, TOP),
            StepResult::Handled
        );
        run_frames(&mut input, 0.32);
        assert_eq!(input.state().stretch(), 0.0);
        assert!(!input.state().is_active());
    }

    #[test]
    fn pinned_touchpad_stretch_recovers_if_touch_ended_is_dropped() {
        let mut input = ElasticInput::default();
        let mut now = 0.0;
        assert_eq!(
            input.step(4.0, TouchPhase::Started, now, TOP),
            StepResult::Handled
        );
        for _ in 0..10 {
            now += 0.008;
            input.step(4.0, TouchPhase::Moved, now, TOP);
        }
        assert!(input.state().stretch() > 5.0);
        // No TouchPhase::Ended ever arrives; after MAX_PINNED_HOLD_SECS + return bounce, it recovers.
        run_frames(&mut input, MAX_PINNED_HOLD_SECS + 0.5);
        assert_eq!(input.state().stretch(), 0.0);
        assert!(!input.state().is_active());
    }

    #[test]
    fn lift_starts_the_return_within_one_frame() {
        let mut input = ElasticInput::default();
        let mut now = 0.0;
        input.step(3.0, TouchPhase::Started, now, TOP);
        // A slow pull, 150 px/s: under Chromium's 200 px/s threshold, so no forward bounce.
        for _ in 0..60 {
            input.state_mut().advance(0.02);
            now += 0.02;
            input.step(3.0, TouchPhase::Moved, now, TOP);
        }
        let before = input.state().stretch();
        assert!(before > 20.0, "{before}");
        input.step(0.0, TouchPhase::Ended, now, TOP);
        input.state_mut().advance(FRAME);
        assert!(
            input.state().stretch() < before,
            "no return after one frame"
        );
        // And it is over within Chromium's bounce back time.
        run_frames(&mut input, 0.3);
        assert_eq!(input.state().stretch(), 0.0);
    }

    /// Drives a fast pull, a lift, then 1 s of frames, with or without the platform's momentum
    /// steps still arriving every 8 ms; returns the stretch after each frame.
    fn lift_trace(momentum: bool) -> Vec<f32> {
        let mut input = ElasticInput::default();
        let mut now = 0.0;
        input.step(6.0, TouchPhase::Started, now, TOP);
        for _ in 0..10 {
            input.state_mut().advance(0.008);
            now += 0.008;
            input.step(6.0, TouchPhase::Moved, now, TOP);
        }
        assert_eq!(
            input.step(0.0, TouchPhase::Ended, now, TOP),
            StepResult::Handled
        );
        let mut dy = 6.0_f32;
        let mut seen = Vec::new();
        for _ in 0..125 {
            now += 0.008;
            if momentum {
                assert_eq!(
                    input.step(dy, TouchPhase::Moved, now, TOP),
                    StepResult::Handled
                );
                dy *= 0.97;
            }
            input.state_mut().advance(0.008);
            seen.push(input.state().stretch());
        }
        seen
    }

    #[test]
    fn momentum_after_the_fingers_lift_does_not_delay_the_return() {
        let with = lift_trace(true);
        let without = lift_trace(false);
        assert_eq!(with, without, "momentum steps changed the return");
        assert!(with.iter().all(|s| *s >= 0.0 && *s <= MAX_STRETCH));
        // Chromium's longest return: 150 ms forward bounce + 300 ms back.
        assert_eq!(
            with[(0.46 / 0.008) as usize],
            0.0,
            "settled while the momentum still ran"
        );
    }

    #[test]
    fn momentum_that_reaches_the_edge_bounces_once_and_the_rest_is_absorbed() {
        let mut input = ElasticInput::default();
        let mut now = 0.0;
        // A flick in the middle of the list: nothing to stretch.
        assert_eq!(
            input.step(8.0, TouchPhase::Started, now, ScrollEdges::default()),
            StepResult::Pass
        );
        input.step(0.0, TouchPhase::Ended, now, ScrollEdges::default());
        // Its momentum reaches the top while still fast.
        now += 0.008;
        assert_eq!(
            input.step(20.0, TouchPhase::Moved, now, TOP),
            StepResult::Handled
        );
        let mut most = 0.0_f32;
        // The rest of the momentum keeps arriving while it bounces: absorbed, no second bounce.
        for i in 0..75 {
            input.state_mut().advance(0.008);
            most = most.max(input.state().stretch());
            if i > 60 {
                assert_eq!(input.state().stretch(), 0.0, "settled after the bounce");
            }
            now += 0.008;
            assert_eq!(
                input.step(10.0, TouchPhase::Moved, now, TOP),
                StepResult::Handled
            );
        }
        assert!(most > 5.0, "a fast arrival bounces visibly: {most}");
        assert!(most <= MAX_STRETCH);
    }

    #[test]
    fn a_wheel_step_after_the_momentum_ended_stretches_as_usual() {
        let mut input = ElasticInput::default();
        input.step(5.0, TouchPhase::Started, 0.0, TOP);
        input.step(0.0, TouchPhase::Ended, 0.01, TOP);
        run_frames(&mut input, 0.5);
        // A mouse wheel half a second later: ordinary input, not momentum.
        assert_eq!(
            input.step(40.0, TouchPhase::Moved, 0.5, TOP),
            StepResult::Handled
        );
        assert!(input.state().stretch() > 5.0);
    }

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
        // The first pixels follow the finger at Chromium's slope (2 * 0.1).
        assert!(stretch_for(10.0) > 1.9);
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
    fn the_curves_are_chromiums() {
        // `StretchAmountForAccumulatedOverscroll` for an 800 px scroller.
        assert!((stretch_for(100.0) - 80.0 * 0.25_f32.tanh()).abs() < 1e-4);
        // Bezier end points, monotone, and bounce forward is quick at the start.
        for curve in [BOUNCE_FORWARDS, BOUNCE_BACKWARDS] {
            let c = CubicBezier::new(curve[0], curve[1], curve[2], curve[3]);
            assert!(c.solve(0.0).abs() < 1e-6 && (c.solve(1.0) - 1.0).abs() < 1e-6);
            let mut prev = 0.0;
            for i in 1..=100 {
                let y = c.solve(i as f64 / 100.0);
                assert!(y >= prev - 1e-9, "{curve:?} not monotone at {i}");
                prev = y;
            }
        }
        assert!(CubicBezier::new(0.25, 1.0, 0.99, 1.0).solve(0.5) > 0.8);
    }

    #[test]
    fn bounce_durations_and_distances_follow_chromium() {
        // 1 px/ms: forward 35 px in 87.5 ms, back in the 300 ms cap.
        let b = Bounce::new(0.0, 1.0, 1000.0, MAX_STRETCH);
        assert_eq!(b.distance, 35.0);
        assert!((b.forwards - 0.0875).abs() < 1e-6 && b.backwards == 0.3);
        // Under 200 px/s the speed is ignored: only the 15 ms/px return.
        let slow = Bounce::new(10.0, 1.0, 150.0, MAX_STRETCH);
        assert_eq!((slow.forwards, slow.distance), (0.0, 10.0));
        assert!((slow.backwards - 0.15).abs() < 1e-6);
        // Fast: capped by the boundary and by 150 ms, in the direction of the stretch or input.
        let fast = Bounce::new(0.0, -1.0, 9000.0, MAX_STRETCH);
        assert_eq!(fast.distance, -MAX_STRETCH);
        assert!((fast.forwards - 0.15).abs() < 1e-6 && fast.backwards == 0.3);
        // The bounce starts where the stretch is, reaches the distance, and ends at rest.
        let mut b = Bounce::new(10.0, 1.0, 1000.0, MAX_STRETCH);
        assert_eq!(b.stretch(), 10.0);
        b.elapsed = b.forwards;
        assert!((b.stretch() - b.distance).abs() < 1e-3);
        b.elapsed = b.forwards + b.backwards;
        assert!(b.is_over() && b.stretch() == 0.0);
    }

    #[test]
    fn the_stretch_limit_is_a_tenth_of_the_scroller_height() {
        for height in [300.0_f32, 800.0, 1400.0] {
            let mut o = Overscroll::default();
            o.set_bounds(height);
            o.push(1.0e6);
            let limit = 0.1 * height;
            assert!(
                o.stretch() <= limit && o.stretch() > 0.99 * limit,
                "{height}"
            );
            // The forward bounce of a fast flick stays inside it too.
            o.cancel();
            o.bounce(30.0, 9000.0);
            let mut most = 0.0_f32;
            while o.advance(FRAME) {
                most = most.max(o.stretch());
            }
            assert!(most <= limit && most > 0.0, "{height}: {most}");
        }
        // A stretch on screen keeps the height it started with.
        let mut o = Overscroll::default();
        o.push(50.0);
        o.set_bounds(300.0);
        assert_eq!(o.stretch(), stretch_for(50.0));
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
        assert!(seen.iter().all(|s| *s >= 0.0 && *s <= MAX_STRETCH));
        assert!(seen.len() >= 6, "snapped back in {} frames", seen.len());
        assert!(held > 0.0);
    }

    #[test]
    fn faster_input_bounces_further_before_it_returns() {
        let extra = |delta: f32, gap: f32| {
            let mut o = Overscroll::default();
            for i in 0..8 {
                if i > 0 {
                    o.advance(gap);
                }
                o.push(delta);
            }
            let held = o.stretch();
            let mut most = held;
            while o.advance(FRAME) {
                most = most.max(o.stretch());
            }
            most - held
        };
        assert!(
            extra(20.0, 1.0 / 120.0) > 1.0,
            "a quick flick carries on outward"
        );
        assert!(extra(1.0, FRAME) < 0.01, "a slow push only returns");
    }

    #[test]
    fn a_wheel_step_lets_go_within_60_ms_and_a_notch_is_ignored() {
        let mut o = Overscroll::default();
        o.push(30.0);
        let held = o.stretch();
        o.advance(0.06);
        o.advance(FRAME);
        assert!(o.stretch() < held, "a single step held longer than 60 ms");
        // A slow stream: the hold stays within 60 ms.
        let mut o = Overscroll::default();
        o.push(3.0);
        o.advance(0.04);
        o.push(3.0);
        let held = o.stretch();
        o.advance(0.06);
        o.advance(FRAME);
        assert!(o.stretch() < held);
        // Chromium shows no overscroll for a notched wheel.
        use gpui::point;
        assert!(!follows_scroll(&ScrollDelta::Lines(point(0.0, 1.0))));
        assert!(follows_scroll(&ScrollDelta::Pixels(point(
            px(0.0),
            px(4.0)
        ))));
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

    #[test]
    fn phaseless_browser_inertia_at_edge_springs_back_while_tail_still_fires() {
        let mut input = ElasticInput::default();
        let mut now = 0.0_f32;
        // Active flick at the top edge (DOM wheel events only emit TouchPhase::Moved).
        for dy in [12.0_f32, 22.0, 32.0] {
            assert_eq!(
                input.step(dy, TouchPhase::Moved, now, TOP),
                StepResult::Handled
            );
            input.state_mut().advance(FRAME);
            now += FRAME;
        }
        let peak = input.state().stretch();
        assert!(peak > 5.0, "expected visible stretch, got {peak}");

        // Browser/OS inertial tail decays exponentially for ~1.5 s (90 frames at 60 Hz).
        let mut dy = 28.0_f32;
        let mut settled_at = None;
        for frame in 1..=90 {
            assert_eq!(
                input.step(dy, TouchPhase::Moved, now, TOP),
                StepResult::Handled
            );
            input.state_mut().advance(FRAME);
            now += FRAME;
            dy = (dy * 0.88).max(1.0);
            if input.state().stretch() == 0.0 && settled_at.is_none() {
                settled_at = Some(frame as f32 * FRAME);
            }
        }
        let elapsed = settled_at.expect("stretch must settle while the inertia tail still fires");
        assert!(
            elapsed <= 0.55,
            "browser inertia should spring back promptly (<= 0.55 s), took {elapsed:.3} s"
        );
        assert_eq!(
            input.state().stretch(),
            0.0,
            "no second bounce on remaining tail"
        );
    }

    #[test]
    fn phaseless_browser_inertia_reaching_edge_bounces_once_and_absorbs_tail() {
        let mut input = ElasticInput::default();
        let mut now = 0.0_f32;
        // Flick mid-list, then inertial decay reaches the top edge.
        for dy in [18.0_f32, 34.0, 44.0, 38.0, 32.0, 27.0] {
            assert_eq!(
                input.step(dy, TouchPhase::Moved, now, ScrollEdges::default()),
                StepResult::Pass
            );
            input.state_mut().advance(FRAME);
            now += FRAME;
        }
        let mut max_stretch = 0.0_f32;
        let mut dy = 22.0_f32;
        for frame in 0..80 {
            assert_eq!(
                input.step(dy, TouchPhase::Moved, now, TOP),
                StepResult::Handled
            );
            input.state_mut().advance(FRAME);
            now += FRAME;
            max_stretch = max_stretch.max(input.state().stretch());
            if frame >= 35 {
                assert_eq!(
                    input.state().stretch(),
                    0.0,
                    "settled within ~0.55 s while tail keeps arriving (frame {frame})"
                );
            }
            dy = (dy * 0.88).max(1.0);
        }
        assert!(
            max_stretch > 4.0,
            "arriving inertia still bounces visibly: {max_stretch}"
        );
    }

    #[test]
    fn phaseless_steady_drag_holds_and_fresh_swipe_breaks_out_of_tail() {
        let mut input = ElasticInput::default();
        let mut now = 0.0_f32;
        // Constant-rate drag must not trip the inertia detector.
        for _ in 0..10 {
            input.step(8.0, TouchPhase::Moved, now, TOP);
            input.state_mut().advance(FRAME);
            now += FRAME;
        }
        assert!(!input.state().is_bouncing(), "steady drag must stay held");

        // Now decay into browser momentum until settled at 0, then immediately swipe hard again.
        let mut dy = 6.0_f32;
        for _ in 0..40 {
            input.step(dy, TouchPhase::Moved, now, TOP);
            input.state_mut().advance(FRAME);
            now += FRAME;
            dy = (dy * 0.85).max(1.0);
        }
        assert_eq!(input.state().stretch(), 0.0);

        // A sharp fresh swipe breaks out of the dying 1 px tail without waiting 150 ms.
        assert_eq!(
            input.step(20.0, TouchPhase::Moved, now, TOP),
            StepResult::Handled
        );
        assert!(
            input.state().stretch() > 2.0,
            "fresh swipe must stretch again immediately, got {}",
            input.state().stretch()
        );
    }

    #[test]
    fn modified_wheel_events_are_ignored_by_overscroll() {
        assert!(!ignores_modifiers(Modifiers::default()));
        assert!(ignores_modifiers(Modifiers::control()));
        assert!(ignores_modifiers(Modifiers::command()));
        assert!(ignores_modifiers(Modifiers::shift()));
        assert!(ignores_modifiers(Modifiers::alt()));
    }

    #[test]
    fn elastic_input_reset_clears_stretch_and_gesture_state_preserving_bounds() {
        let mut input = ElasticInput::default();
        input.state_mut().set_bounds(500.0);
        assert_eq!(
            input.step(30.0, TouchPhase::Started, 0.0, TOP),
            StepResult::Handled
        );
        assert!(input.state().stretch() > 0.0);
        input.reset();
        assert_eq!(input.state().stretch(), 0.0);
        assert!(!input.state().is_active());
        // Bounds stay at 500 px (cap 50 px) and stale pinned fingers are cleared.
        input.state_mut().push(1.0e6);
        assert!(
            input.state().stretch() <= 50.0 && input.state().stretch() > 49.0,
            "expected preserved 50 px cap, got {}",
            input.state().stretch()
        );
    }

    /// A bottom-aligned, tail-following `list` of 20 px rows in an elastic viewport.
    struct Chat {
        list: ListState,
        elastic: ElasticScroll,
    }

    impl gpui::Render for Chat {
        fn render(
            &mut self,
            window: &mut Window,
            cx: &mut gpui::Context<Self>,
        ) -> impl IntoElement {
            let stretch = self.elastic.frame(true, window, cx);
            let edges = self.list.clone();
            let rows = gpui::list(self.list.clone(), |_, _, _| {
                div().w_full().h(px(20.0)).into_any_element()
            })
            .size_full();
            div()
                .w(px(100.0))
                .h(px(100.0))
                .flex()
                .flex_col()
                .child(elastic_viewport(
                    &self.elastic,
                    stretch,
                    move || ScrollEdges::of_list(&edges),
                    rows,
                ))
        }
    }

    fn chat(
        rows: usize,
        cx: &mut gpui::TestAppContext,
    ) -> (gpui::Entity<Chat>, &mut gpui::VisualTestContext) {
        let list = ListState::new(rows, gpui::ListAlignment::Bottom, px(40.0));
        list.set_follow_mode(gpui::FollowMode::Tail);
        let (view, cx) = cx.add_window_view(|_, _| Chat {
            list,
            elastic: ElasticScroll::new(),
        });
        cx.run_until_parked();
        (view, cx)
    }

    fn wheel(cx: &mut gpui::VisualTestContext, dy: f32) {
        cx.simulate_event(ScrollEvent {
            position: gpui::point(px(50.0), px(50.0)),
            delta: ScrollDelta::Pixels(gpui::point(px(0.0), px(dy))),
            touch_phase: TouchPhase::Moved,
            ..Default::default()
        });
        cx.run_until_parked();
    }

    #[gpui::test]
    fn a_list_bounce_keeps_following_and_new_rows_start_none(cx: &mut gpui::TestAppContext) {
        let (view, cx) = chat(30, cx);
        let (list, elastic) = view.read_with(cx, |v, _| (v.list.clone(), v.elastic.clone()));
        let bottom = ScrollEdges {
            top: false,
            bottom: true,
        };
        assert_eq!(ScrollEdges::of_list(&list), bottom);

        // Streaming: rows arrive at the tail and nothing moves by itself.
        list.splice(30..30, 5);
        view.update(cx, |_, cx| cx.notify());
        cx.run_until_parked();
        assert!(!elastic.is_active());
        assert_eq!(ScrollEdges::of_list(&list), bottom);

        wheel(cx, -30.0);
        assert!(elastic.stretch() < 0.0);
        assert!(list.is_following_tail());
    }

    #[gpui::test]
    fn a_list_reports_its_top_and_a_short_one_has_no_edges(cx: &mut gpui::TestAppContext) {
        let (view, cx) = chat(30, cx);
        let list = view.read_with(cx, |v, _| v.list.clone());
        list.scroll_to(gpui::ListOffset {
            item_ix: 0,
            offset_in_item: px(0.0),
        });
        view.update(cx, |_, cx| cx.notify());
        cx.run_until_parked();
        assert_eq!(
            ScrollEdges::of_list(&list),
            ScrollEdges {
                top: true,
                bottom: false
            }
        );

        list.splice(0..30, 2);
        view.update(cx, |_, cx| cx.notify());
        cx.run_until_parked();
        assert_eq!(ScrollEdges::of_list(&list), ScrollEdges::default());
    }
}
