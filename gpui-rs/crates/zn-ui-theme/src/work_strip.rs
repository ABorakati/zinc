//! The thin strip under the top bar that fills while Zinc brings the library up to date in the
//! background, in the accent colour. It lies over the content, so nothing moves for it.

use std::time::Duration;

use gpui::prelude::FluentBuilder as _;
use gpui::{
    Animation, AnimationExt as _, AnyElement, BoxShadow, InteractiveElement as _, IntoElement as _,
    ParentElement as _, Role, StatefulInteractiveElement as _, Styled as _, div, linear_color_stop,
    linear_gradient, point, px, relative, white,
};
use web_time::Instant;

use crate::{ThemeTokens, with_alpha};

const HEIGHT: f32 = 2.;
/// Work that is over sooner never shows the strip.
const SHOW_AFTER: Duration = Duration::from_millis(150);
/// How long a strip that showed stays at least, so it never flashes by.
const SHOWN_FOR: Duration = Duration::from_millis(600);
const FADE_IN: Duration = Duration::from_millis(250);
const FADE_OUT: Duration = Duration::from_millis(450);
/// The fill closes most of the distance to the real progress in this time, so steps look smooth.
const GLIDE: Duration = Duration::from_millis(140);
/// One pass of the soft light along the fill.
const SHEEN: Duration = Duration::from_millis(1800);
const SHEEN_W: f32 = 140.;
/// How often the strip is drawn while animation is turned off in the system.
const STILL_REDRAW: Duration = Duration::from_millis(250);

/// Whether the strip shows, and how far it is filled. Worked out from the clock on every frame.
#[derive(Debug, Default)]
pub struct WorkStrip {
    since: Option<Instant>,
    shown: Option<Instant>,
    /// Full since then, and fading.
    full: Option<Instant>,
    drawn_at: Option<Instant>,
    fill: f32,
}

impl WorkStrip {
    /// Call on every draw with `(done, total)` of the running work, if any. Returns when to draw
    /// again if no animation asks for it. `still`: animation is turned off.
    pub fn update(&mut self, progress: Option<(usize, usize)>, still: bool) -> Option<Duration> {
        self.update_at(progress, still, Instant::now())
    }

    fn update_at(
        &mut self,
        progress: Option<(usize, usize)>,
        still: bool,
        now: Instant,
    ) -> Option<Duration> {
        let elapsed = self
            .drawn_at
            .replace(now)
            .map_or(Duration::ZERO, |at| now - at);
        if let Some((done, total)) = progress {
            let since = *self.since.get_or_insert(now);
            if self.full.take().is_some() {
                self.fill = 0.;
            }
            if self.shown.is_none() {
                let ran = now - since;
                if ran < SHOW_AFTER {
                    return Some(SHOW_AFTER - ran);
                }
                self.shown = Some(now);
                self.fill = 0.;
            }
            self.glide_to(done as f32 / total.max(1) as f32, elapsed, still);
        } else {
            self.since = None;
            let Some(shown) = self.shown else {
                self.drawn_at = None;
                return None;
            };
            self.glide_to(1., elapsed, still);
            if self.fill > 0.995 && now - shown >= SHOWN_FOR {
                self.fill = 1.;
                if now - *self.full.get_or_insert(now) >= FADE_OUT {
                    *self = Self::default();
                    return None;
                }
            }
        }
        still.then_some(STILL_REDRAW)
    }

    fn glide_to(&mut self, target: f32, elapsed: Duration, still: bool) {
        // Never backwards: more work can come in while the strip fills.
        let left = (target.clamp(0., 1.) - self.fill).max(0.);
        let step = if still {
            1.
        } else {
            1. - (-elapsed.as_secs_f32() / GLIDE.as_secs_f32()).exp()
        };
        self.fill += left * step;
    }

    /// How full the strip is, in percent; `None` while it does not show.
    pub fn percent(&self) -> Option<u32> {
        self.shown.map(|_| (self.fill * 100.).floor() as u32)
    }

    fn opacity(&self, now: Instant) -> f32 {
        let share = |since: Instant, of: Duration| {
            ((now - since).as_secs_f32() / of.as_secs_f32()).clamp(0., 1.)
        };
        let fade_in = self.shown.map_or(0., |at| share(at, FADE_IN));
        let fade_out = self.full.map_or(0., |at| share(at, FADE_OUT));
        fade_in.min(1. - fade_out)
    }

    /// The strip as of the last `update`, along the top edge of the (relative) element it is put in.
    pub fn render(&self, still: bool, theme: &ThemeTokens) -> Option<AnyElement> {
        let (shown, now) = (self.shown?, self.drawn_at?);
        let accent = theme.primary;
        let sheen_at = ((now - shown).as_secs_f32() / SHEEN.as_secs_f32()).fract() * 1.3 - 0.15;
        let light = white().opacity(if theme.dark { 0.45 } else { 0.6 });
        let sheen = |angle: f32| {
            div().h_full().w(px(SHEEN_W / 2.)).bg(linear_gradient(
                angle,
                linear_color_stop(light.opacity(0.), 0.),
                linear_color_stop(light, 1.),
            ))
        };
        let fill = div()
            .relative()
            .h_full()
            .w(relative(self.fill))
            .child(
                div()
                    .relative()
                    .size_full()
                    .overflow_hidden()
                    .rounded_r(px(HEIGHT / 2.))
                    .bg(linear_gradient(
                        90.,
                        linear_color_stop(with_alpha(accent, 0.35), 0.),
                        linear_color_stop(accent, 1.),
                    ))
                    .when(!still, |bar| {
                        bar.child(
                            div()
                                .absolute()
                                .top_0()
                                .h_full()
                                .left(relative(sheen_at))
                                .ml(px(-SHEEN_W / 2.))
                                .flex()
                                .child(sheen(90.))
                                .child(sheen(270.)),
                        )
                    }),
            )
            // A soft glow at the head.
            .child(
                div()
                    .absolute()
                    .top_0()
                    .right_0()
                    .h_full()
                    .w(px(28.))
                    .max_w_full()
                    .rounded_full()
                    .shadow(vec![BoxShadow {
                        color: with_alpha(accent, if theme.dark { 0.7 } else { 0.5 }),
                        offset: point(px(0.), px(0.)),
                        blur_radius: px(7.),
                        spread_radius: px(0.),
                        inset: false,
                    }]),
            );
        let strip = div()
            .id("library-work-strip")
            .debug_selector(|| "library-work-strip".into())
            .role(Role::ProgressIndicator)
            .aria_label(crate::tr(zn_i18n::MsgId::A11yUpdatingLibrary))
            .aria_numeric_value(f64::from(self.percent().unwrap_or(0)))
            .aria_min_numeric_value(0.)
            .aria_max_numeric_value(100.)
            .absolute()
            .top_0()
            .left_0()
            .w_full()
            .h(px(HEIGHT))
            .bg(with_alpha(accent, 0.14))
            .opacity(self.opacity(now))
            .child(fill);
        // Only asks for the next frame; what it looks like comes from `update`.
        Some(
            strip
                .with_animation(
                    "library-work-strip-frames",
                    Animation::new(SHEEN).repeat().with_max_fps(60.),
                    |strip, _| strip,
                )
                .into_any_element(),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const FRAME: Duration = Duration::from_millis(16);

    /// Draws a frame every 16 ms for `ms` and returns the fill of each.
    fn run(
        strip: &mut WorkStrip,
        now: &mut Instant,
        ms: u64,
        progress: Option<(usize, usize)>,
    ) -> Vec<f32> {
        (0..ms / 16)
            .map(|_| {
                *now += FRAME;
                strip.update_at(progress, false, *now);
                strip.fill
            })
            .collect()
    }

    #[test]
    fn short_work_never_shows_and_asks_to_be_drawn_when_it_would() {
        let mut now = Instant::now();
        let mut strip = WorkStrip::default();
        assert_eq!(strip.update_at(Some((0, 10)), false, now), Some(SHOW_AFTER));
        run(&mut strip, &mut now, 128, Some((5, 10)));
        assert_eq!(strip.percent(), None);
        run(&mut strip, &mut now, 500, None);
        assert_eq!(strip.percent(), None);
    }

    #[test]
    fn it_fills_smoothly_up_to_the_real_progress_and_never_goes_back() {
        let mut now = Instant::now();
        let mut strip = WorkStrip::default();
        let mut fills = run(&mut strip, &mut now, 1200, Some((50, 100)));
        assert_eq!(strip.percent(), Some(49));
        // More items came in: half of the old total is a quarter of the new one.
        fills.extend(run(&mut strip, &mut now, 400, Some((50, 200))));
        fills.extend(run(&mut strip, &mut now, 1200, Some((180, 200))));
        assert_eq!(strip.percent(), Some(89));
        assert!(
            fills.windows(2).all(|w| w[1] >= w[0]),
            "went back: {fills:?}"
        );
        assert!(
            fills.windows(2).all(|w| w[1] - w[0] < 0.08),
            "jumped: {fills:?}"
        );
    }

    #[test]
    fn it_is_full_before_it_fades_and_then_it_is_gone() {
        let mut now = Instant::now();
        let mut strip = WorkStrip::default();
        run(&mut strip, &mut now, 700, Some((50, 100)));
        while strip.full.is_none() {
            run(&mut strip, &mut now, 16, None);
            assert!(strip.opacity(now) > 0.99, "fades before it is full");
        }
        assert_eq!(strip.percent(), Some(100));
        run(&mut strip, &mut now, 224, None);
        assert!((0.3..0.7).contains(&strip.opacity(now)));
        run(&mut strip, &mut now, 320, None);
        assert_eq!(strip.percent(), None);
        assert_eq!(strip.update_at(None, false, now), None);
    }

    #[test]
    fn work_that_comes_back_while_it_fades_starts_a_new_fill() {
        let mut now = Instant::now();
        let mut strip = WorkStrip::default();
        run(&mut strip, &mut now, 700, Some((50, 100)));
        while strip.full.is_none() {
            run(&mut strip, &mut now, 16, None);
        }
        run(&mut strip, &mut now, 16, Some((0, 100)));
        assert_eq!(strip.percent(), Some(0));
        assert!(strip.opacity(now) > 0.99);
    }

    #[test]
    fn without_animation_it_shows_the_real_progress_at_once_and_draws_rarely() {
        let mut now = Instant::now();
        let mut strip = WorkStrip::default();
        strip.update_at(Some((0, 100)), true, now);
        now += SHOW_AFTER;
        assert_eq!(
            strip.update_at(Some((40, 100)), true, now),
            Some(STILL_REDRAW)
        );
        assert_eq!(strip.percent(), Some(40));
    }
}
