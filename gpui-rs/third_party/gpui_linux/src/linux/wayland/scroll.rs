// Zinc: Smooth 1:1 Wayland touchpad scrolling, TouchPhase lifecycle, and kinetic momentum.
//
// Upstream gpui_linux 1.30.2 multiplies Wayland continuous touchpad deltas by 3.0, ignores
// `wl_pointer::Event::AxisStop`, hardcodes `TouchPhase::Moved`, and does not synthesize kinetic
// inertia (unlike macOS AppKit and Windows DirectManipulation). This module implements the pure
// velocity tracker and frame-rate-independent exponential deceleration curve used by
// `wayland/client.rs`.

use std::time::{Duration, Instant};

use gpui::{Pixels, Point, point, px};

/// Wayland `wl_pointer::Event::Axis` continuous values scaled for crisp browser/GTK4-like travel.
pub(crate) const TOUCHPAD_SCROLL_SCALE: f32 = 1.35;

/// Exponential friction coefficient (s^-1). Total glide distance for initial speed `v` is `v / k`:
/// e.g. 1500 px/s -> ~682 px over ~2.1 s, 2000 px/s -> ~902 px.
pub(crate) const KINETIC_FRICTION: f32 = 2.2;

/// Minimum lift speed (px/s) required to start kinetic momentum.
pub(crate) const KINETIC_MIN_START_PX_S: f32 = 120.0;

/// Maximum initial fling speed (px/s) to guard against timestamp jitter spikes.
const KINETIC_MAX_START_PX_S: f32 = 5500.0;

/// Speed (px/s) below which kinetic glide stops cleanly.
pub(crate) const KINETIC_STOP_PX_S: f32 = 15.0;

/// If fingers pause on the touchpad for longer than this before lifting, do not fling.
const LIFT_PAUSE_CUTOFF_SECS: f32 = 0.080;

/// Exponential moving average time constant (seconds) for gesture velocity smoothing.
const VELOCITY_EMA_TAU_SECS: f32 = 0.035;

/// Assumed frame duration when a flick has only a single motion sample before `AxisStop`.
const SINGLE_SAMPLE_DT_SECS: f32 = 0.016;

/// Kinetic timer cadence (~125 Hz for silky frame pacing on 60–144 Hz panels).
pub(crate) const KINETIC_TICK_INTERVAL: Duration = Duration::from_millis(8);

const AXIS_VERTICAL: u8 = 1 << 0;
const AXIS_HORIZONTAL: u8 = 1 << 1;

/// Tracks an active two-finger touchpad scroll gesture on Wayland.
#[derive(Debug, Default)]
pub(crate) struct TouchpadScrollTracker {
    /// True between the first continuous finger `Axis` frame and `AxisStop` (or cancel).
    pub(crate) active: bool,
    /// Set when `wl_pointer::Event::AxisStop` arrives before the closing `Frame`.
    pub(crate) axis_stopped: bool,
    /// Bitmask of axes (`AXIS_VERTICAL` / `AXIS_HORIZONTAL`) currently active in this gesture.
    active_axes: u8,
    /// Bitmask of axes that received `AxisStop` before the current `Frame`.
    stopped_axes: u8,
    last_sample_time: Option<Instant>,
    last_delta: Point<f32>,
    /// Sub-millisecond coalesced delta carried into the next velocity sample.
    pending_delta: Point<f32>,
    sample_count: u32,
    velocity: Point<f32>,
}

impl TouchpadScrollTracker {
    /// Record an `AxisStop` for one Wayland scroll axis before the closing `Frame`.
    pub(crate) fn mark_axis_stopped(&mut self, vertical: bool) {
        self.axis_stopped = true;
        self.stopped_axes |= if vertical {
            AXIS_VERTICAL
        } else {
            AXIS_HORIZONTAL
        };
    }

    /// Update active axes for the current `Frame` and return `true` only when every active axis
    /// has stopped (so a horizontal `AxisStop` mid-vertical swipe does not cut off the gesture).
    pub(crate) fn finish_frame_axes(
        &mut self,
        continuous: Option<Point<Pixels>>,
    ) -> bool {
        if let Some(delta) = continuous {
            if f32::from(delta.y).abs() > 0.0 {
                self.active_axes |= AXIS_VERTICAL;
            }
            if f32::from(delta.x).abs() > 0.0 {
                self.active_axes |= AXIS_HORIZONTAL;
            }
        }
        let stopped_mask = std::mem::take(&mut self.stopped_axes);
        let any_stopped = std::mem::take(&mut self.axis_stopped);
        if !any_stopped {
            return false;
        }
        self.active_axes &= !stopped_mask;
        self.active_axes == 0
    }

    /// Record a continuous touchpad pixel delta at `now` and update the smoothed velocity estimate.
    pub(crate) fn record_sample(&mut self, delta: Point<Pixels>, now: Instant) {
        let dx = f32::from(delta.x);
        let dy = f32::from(delta.y);
        if dx == 0.0 && dy == 0.0 {
            return;
        }

        if let Some(prev_time) = self.last_sample_time {
            let dt = now.saturating_duration_since(prev_time).as_secs_f32();
            if dt >= 0.001 {
                let eff_dx = self.pending_delta.x + dx;
                let eff_dy = self.pending_delta.y + dy;
                self.pending_delta = point(0.0, 0.0);
                if dt > LIFT_PAUSE_CUTOFF_SECS {
                    // Fingers paused mid-gesture; restart velocity estimation cleanly.
                    self.velocity = point(0.0, 0.0);
                    self.sample_count = 1;
                } else {
                    let inst_vx = eff_dx / dt;
                    let inst_vy = eff_dy / dt;
                    if self.sample_count <= 1 {
                        self.velocity = point(inst_vx, inst_vy);
                    } else {
                        let alpha = 1.0 - (-dt / VELOCITY_EMA_TAU_SECS).exp();
                        self.velocity.x += alpha * (inst_vx - self.velocity.x);
                        self.velocity.y += alpha * (inst_vy - self.velocity.y);
                    }
                    self.sample_count = self.sample_count.saturating_add(1);
                }
                self.last_sample_time = Some(now);
                self.last_delta = point(eff_dx, eff_dy);
            } else {
                // Sub-millisecond coalesced events: accumulate without dividing by ~0.
                self.pending_delta.x += dx;
                self.pending_delta.y += dy;
                self.last_delta.x += dx;
                self.last_delta.y += dy;
            }
        } else {
            self.last_sample_time = Some(now);
            self.last_delta = point(dx, dy);
            self.pending_delta = point(0.0, 0.0);
            self.sample_count = 1;
            self.velocity = point(0.0, 0.0);
        }
    }

    /// Consume the gesture state on `AxisStop` and return the initial fling velocity (px/s)
    /// if the lift was fast enough to trigger kinetic momentum.
    pub(crate) fn finish_and_take_fling_velocity(&mut self, now: Instant) -> Option<Point<f32>> {
        let last_time = self.last_sample_time.take();
        let last_delta = self.last_delta;
        let sample_count = self.sample_count;
        let mut velocity = self.velocity;

        self.active = false;
        self.axis_stopped = false;
        self.active_axes = 0;
        self.stopped_axes = 0;
        self.last_delta = point(0.0, 0.0);
        self.pending_delta = point(0.0, 0.0);
        self.sample_count = 0;
        self.velocity = point(0.0, 0.0);

        let last_time = last_time?;
        let idle = now.saturating_duration_since(last_time).as_secs_f32();
        if idle > LIFT_PAUSE_CUTOFF_SECS {
            return None;
        }

        if sample_count == 1 {
            let dt = idle.clamp(SINGLE_SAMPLE_DT_SECS, LIFT_PAUSE_CUTOFF_SECS);
            velocity = point(last_delta.x / dt, last_delta.y / dt);
        }

        let speed = velocity.x.hypot(velocity.y);
        if !speed.is_finite() || speed < KINETIC_MIN_START_PX_S {
            return None;
        }

        if speed > KINETIC_MAX_START_PX_S {
            let scale = KINETIC_MAX_START_PX_S / speed;
            velocity.x *= scale;
            velocity.y *= scale;
        }

        Some(velocity)
    }

    /// Reset all gesture tracking state (e.g. on pointer leave or button press).
    pub(crate) fn reset(&mut self) {
        self.active = false;
        self.axis_stopped = false;
        self.active_axes = 0;
        self.stopped_axes = 0;
        self.last_sample_time = None;
        self.last_delta = point(0.0, 0.0);
        self.pending_delta = point(0.0, 0.0);
        self.sample_count = 0;
        self.velocity = point(0.0, 0.0);
    }
}

/// Pure exponential-friction integrator for kinetic momentum ticks.
#[derive(Debug, Clone, Copy)]
pub(crate) struct KineticPhysics {
    velocity: Point<f32>,
}

impl KineticPhysics {
    pub(crate) fn new(velocity: Point<f32>) -> Self {
        Self { velocity }
    }

    /// Advance by `dt` seconds using the exact analytical integral of `v * exp(-k * t)`.
    /// Returns `Some(pixel_delta)` while gliding, or `None` once velocity drops below threshold.
    pub(crate) fn step(&mut self, dt_secs: f32) -> Option<Point<Pixels>> {
        let dt = dt_secs.clamp(0.0, 0.05);
        if dt <= 0.0 {
            return Some(point(px(0.0), px(0.0)));
        }

        let speed = self.velocity.x.hypot(self.velocity.y);
        if !speed.is_finite() || speed < KINETIC_STOP_PX_S {
            self.velocity = point(0.0, 0.0);
            return None;
        }

        let decay = (-KINETIC_FRICTION * dt).exp();
        let factor = (1.0 - decay) / KINETIC_FRICTION;
        let step = point(px(self.velocity.x * factor), px(self.velocity.y * factor));

        self.velocity.x *= decay;
        self.velocity.y *= decay;

        Some(step)
    }

    /// Whether the glide has slowed below the stop threshold.
    pub(crate) fn is_finished(&self) -> bool {
        let speed = self.velocity.x.hypot(self.velocity.y);
        !speed.is_finite() || speed < KINETIC_STOP_PX_S
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn constant_speed_drag_converges_to_true_velocity() {
        let mut tracker = TouchpadScrollTracker::default();
        let t0 = Instant::now();
        // 1000 px/s downward at 100 Hz (10 px every 10 ms) for 150 ms
        for i in 0..15 {
            tracker.active = true;
            tracker.record_sample(point(px(0.0), px(-10.0)), t0 + Duration::from_millis(i * 10));
        }
        let v = tracker
            .finish_and_take_fling_velocity(t0 + Duration::from_millis(150))
            .expect("should produce fling velocity");
        assert!(
            (v.y + 1000.0).abs() < 40.0,
            "expected ~ -1000 px/s, got {}",
            v.y
        );
        assert!(v.x.abs() < 1e-3);
    }

    #[test]
    fn pausing_fingers_before_lift_suppresses_fling() {
        let mut tracker = TouchpadScrollTracker::default();
        let t0 = Instant::now();
        for i in 0..8 {
            tracker.active = true;
            tracker.record_sample(point(px(0.0), px(-15.0)), t0 + Duration::from_millis(i * 10));
        }
        // User holds fingers still for 100 ms before lifting
        let v = tracker.finish_and_take_fling_velocity(t0 + Duration::from_millis(170));
        assert!(v.is_none(), "expected no fling after pause, got {v:?}");
    }

    #[test]
    fn slow_drag_below_threshold_does_not_fling() {
        let mut tracker = TouchpadScrollTracker::default();
        let t0 = Instant::now();
        for i in 0..10 {
            tracker.active = true;
            tracker.record_sample(point(px(0.0), px(-0.5)), t0 + Duration::from_millis(i * 10));
        }
        let v = tracker.finish_and_take_fling_velocity(t0 + Duration::from_millis(100));
        assert!(v.is_none());
    }

    #[test]
    fn kinetic_distance_is_frame_rate_independent() {
        let integrate = |dt: f32| -> f32 {
            let mut phys = KineticPhysics::new(point(0.0, -2000.0));
            let mut total = 0.0;
            for _ in 0..500 {
                if let Some(d) = phys.step(dt) {
                    total += f32::from(d.y);
                } else {
                    break;
                }
            }
            total
        };

        let dist_125hz = integrate(0.008);
        let dist_60hz = integrate(1.0 / 60.0);
        // Expected analytic total: -(2000 - 15) / 2.2 ≈ -902.3 px
        assert!(
            (dist_125hz - dist_60hz).abs() < 2.0,
            "125Hz={dist_125hz}, 60Hz={dist_60hz}"
        );
        assert!(dist_125hz < -880.0 && dist_125hz > -925.0);
    }

    #[test]
    fn horizontal_axis_stop_during_vertical_swipe_does_not_end_gesture() {
        let mut tracker = TouchpadScrollTracker::default();
        // Frame 1: diagonal start (both vertical & horizontal active).
        assert!(!tracker.finish_frame_axes(Some(point(px(1.0), px(-12.0)))));
        // Frame 2: horizontal axis stops while vertical continues moving.
        tracker.mark_axis_stopped(false);
        assert!(
            !tracker.finish_frame_axes(Some(point(px(0.0), px(-14.0)))),
            "horizontal AxisStop must not terminate active vertical scroll"
        );
        // Frame 3: vertical axis stops -> gesture ends cleanly.
        tracker.mark_axis_stopped(true);
        assert!(tracker.finish_frame_axes(None));
    }
}
