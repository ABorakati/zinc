//! Remembering the main window's position and size between launches.
//!
//! Everything here is plain data and arithmetic so it can be unit-tested without a window or a
//! display; the desktop app converts GPUI's `WindowBounds` / `PlatformDisplay` values to and
//! from these types.
//!
//! Coordinates are whatever the platform reports for `Window::window_bounds()`, which is the same
//! space as that platform's `PlatformDisplay::bounds()` (global on Windows and X11, relative to
//! the window's screen on macOS). Saved frames are only compared with displays on the machine
//! that wrote them, so the difference never matters.

use serde::{Deserialize, Serialize};

/// The default window size: 1320 × 804, shrunk to fit small screens (but never below 960 × 640).
pub const DEFAULT_WINDOW_SIZE: (f32, f32) = (1320.0, 804.0);

/// Fraction of the window that must lie on a connected screen for a saved position to be reused.
const MIN_VISIBLE_FRACTION: f32 = 0.5;

/// Whether the window was a normal window, maximized, or full screen.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
#[serde(rename_all = "lowercase")]
pub enum WindowFrameState {
    #[default]
    Windowed,
    Maximized,
    Fullscreen,
}

/// The window frame stored in `prefs.json` under `window_frame`.
///
/// `x`/`y`/`width`/`height` are the window's normal (restored) bounds, also when it was
/// maximized or full screen, so un-maximizing after a restore goes back to the right place.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct SavedWindowFrame {
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
    #[serde(default)]
    pub state: WindowFrameState,
    /// Stable identifier of the display the window was on, when the platform reports one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub display: Option<String>,
}

impl SavedWindowFrame {
    /// Builds a frame from reported bounds, rejecting nonsense (non-finite or empty sizes, as
    /// some platforms report for a minimized or not-yet-mapped window).
    pub fn new(rect: Rect, state: WindowFrameState, display: Option<String>) -> Option<Self> {
        let finite = [rect.x, rect.y, rect.width, rect.height]
            .iter()
            .all(|v| v.is_finite());
        if !finite || rect.width < 1.0 || rect.height < 1.0 {
            return None;
        }
        Some(Self {
            x: rect.x,
            y: rect.y,
            width: rect.width,
            height: rect.height,
            state,
            display,
        })
    }

    pub fn rect(&self) -> Rect {
        Rect::new(self.x, self.y, self.width, self.height)
    }
}

/// An axis-aligned rectangle in logical pixels.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Rect {
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
}

impl Rect {
    pub const fn new(x: f32, y: f32, width: f32, height: f32) -> Self {
        Self {
            x,
            y,
            width,
            height,
        }
    }

    fn area(&self) -> f32 {
        self.width.max(0.0) * self.height.max(0.0)
    }

    fn intersection_area(&self, other: &Rect) -> f32 {
        let w = (self.x + self.width).min(other.x + other.width) - self.x.max(other.x);
        let h = (self.y + self.height).min(other.y + other.height) - self.y.max(other.y);
        w.max(0.0) * h.max(0.0)
    }

    fn contains_point(&self, x: f32, y: f32) -> bool {
        x >= self.x && x < self.x + self.width && y >= self.y && y < self.y + self.height
    }

    fn center(&self) -> (f32, f32) {
        (self.x + self.width / 2.0, self.y + self.height / 2.0)
    }
}

/// A connected display, as the app sees it at launch.
#[derive(Clone, Debug, PartialEq)]
pub struct DisplayInfo {
    /// Stable identifier (`PlatformDisplay::uuid()`), when the platform has one.
    pub uuid: Option<String>,
    /// Full bounds of the display.
    pub bounds: Rect,
    /// Usable area (without taskbar / dock / menu bar), used to cap the window size.
    pub visible: Rect,
}

/// What the launch asked for, besides the saved frame.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct LaunchRequest {
    /// Explicit `--width` / `--height`; they win over the saved size.
    pub width: Option<f32>,
    pub height: Option<f32>,
    /// `window_min_size` passed to GPUI.
    pub min_size: (f32, f32),
    /// False where the app cannot place its own window (Wayland): only the size is restored.
    pub can_position: bool,
}

/// Where the window goes.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Placement {
    /// Exactly at these bounds.
    At(Rect),
    /// Centred on the chosen display, at this size.
    Centered { width: f32, height: f32 },
}

/// The decision for opening the window.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct WindowPlan {
    /// Index into the `displays` slice to open on; `None` means the primary display.
    pub display: Option<usize>,
    pub placement: Placement,
    pub state: WindowFrameState,
    /// True when the saved frame was used (fully or for its size only).
    pub restored: bool,
}

/// The window size used when nothing was saved: 1320 × 804, shrunk to the display (keeping a
/// margin), but never below 960 × 640.
pub fn default_window_size(display: Option<&Rect>) -> (f32, f32) {
    let (w, h) = DEFAULT_WINDOW_SIZE;
    match display {
        Some(d) => {
            let max_w = (d.width - 48.0).max(960.0);
            let max_h = (d.height - 96.0).max(640.0);
            (w.min(max_w), h.min(max_h))
        }
        None => (1280.0, 780.0),
    }
}

/// Clamps one dimension to at least `min` and at most `max` (the minimum wins if they clash,
/// because the window cannot be made smaller than its minimum size anyway).
fn clamp_dim(value: f32, min: f32, max: f32) -> f32 {
    value.min(max).max(min)
}

/// Decides where and how big the main window opens.
///
/// - Nothing saved: the default size, centred on the primary display.
/// - Saved on a display that is no longer connected, or mostly off every connected screen:
///   same as nothing saved.
/// - Otherwise the saved frame, its size capped to the display it lands on and raised to the
///   minimum size, on that display, maximized / full screen again if it was.
/// - Explicit `--width` / `--height` replace the saved size and open a normal window.
/// - Without positioning support (`can_position == false`), only the size is restored and the
///   window is centred.
pub fn plan_window(
    saved: Option<&SavedWindowFrame>,
    displays: &[DisplayInfo],
    primary: Option<usize>,
    launch: LaunchRequest,
) -> WindowPlan {
    let primary_bounds = primary.and_then(|i| displays.get(i)).map(|d| &d.bounds);
    let fallback = || {
        let (w, h) = default_window_size(primary_bounds);
        WindowPlan {
            display: None,
            placement: Placement::Centered {
                width: launch.width.unwrap_or(w),
                height: launch.height.unwrap_or(h),
            },
            state: WindowFrameState::Windowed,
            restored: false,
        }
    };
    let Some(saved) = saved else {
        return fallback();
    };
    let Some(frame) = SavedWindowFrame::new(saved.rect(), saved.state, saved.display.clone())
    else {
        return fallback();
    };

    // The display it was on must still be there.
    let saved_display = match &frame.display {
        Some(id) => match displays.iter().position(|d| d.uuid.as_deref() == Some(id)) {
            Some(i) => Some(i),
            None => return fallback(),
        },
        None => None,
    };

    let overridden = launch.width.is_some() || launch.height.is_some();
    let state = if overridden {
        WindowFrameState::Windowed
    } else {
        frame.state
    };

    if !launch.can_position {
        // Wayland: the compositor places the window; restore the size only.
        let display = saved_display.or(primary);
        let cap = display.and_then(|i| displays.get(i)).map(|d| d.visible);
        let (w, h) = sized(&frame, cap.as_ref(), launch);
        return WindowPlan {
            display: saved_display,
            placement: Placement::Centered {
                width: w,
                height: h,
            },
            state,
            restored: true,
        };
    }

    // The display holding the window's centre is the one it opens on (Windows requires the
    // centre to be on the target display). Prefer the saved display when the window straddles.
    let (cx, cy) = frame.rect().center();
    let target = saved_display
        .filter(|&i| displays[i].bounds.contains_point(cx, cy))
        .or_else(|| {
            displays
                .iter()
                .position(|d| d.bounds.contains_point(cx, cy))
        });
    let Some(target) = target else {
        return fallback();
    };
    let display = &displays[target];
    let (w, h) = sized(&frame, Some(&display.visible), launch);
    let mut rect = Rect::new(frame.x, frame.y, w, h);

    let visible: f32 = displays
        .iter()
        .map(|d| rect.intersection_area(&d.bounds))
        .sum();
    if visible < rect.area() * MIN_VISIBLE_FRACTION {
        return fallback();
    }
    // Keep the title bar reachable: never above the top of the display.
    if rect.y < display.bounds.y {
        rect.y = display.bounds.y;
    }

    WindowPlan {
        display: Some(target),
        placement: Placement::At(rect),
        state,
        restored: true,
    }
}

/// The saved size with explicit overrides applied, capped to `cap` and raised to the minimum.
/// Explicit sizes are used as given.
fn sized(frame: &SavedWindowFrame, cap: Option<&Rect>, launch: LaunchRequest) -> (f32, f32) {
    let (max_w, max_h) = cap.map_or((f32::INFINITY, f32::INFINITY), |c| (c.width, c.height));
    let w = launch
        .width
        .unwrap_or_else(|| clamp_dim(frame.width, launch.min_size.0, max_w));
    let h = launch
        .height
        .unwrap_or_else(|| clamp_dim(frame.height, launch.min_size.1, max_h));
    (w, h)
}

/// True when a launch must neither read nor write the remembered window frame: the demo
/// library, or automated runs (`ZN_AUTOMATION` set to anything but empty / `0` / `false`).
pub fn window_frame_disabled(demo: bool, automation_env: Option<&str>) -> bool {
    if demo {
        return true;
    }
    match automation_env.map(str::trim) {
        None | Some("") | Some("0") => false,
        Some(v) => !v.eq_ignore_ascii_case("false"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MIN: (f32, f32) = (800.0, 540.0);

    fn launch() -> LaunchRequest {
        LaunchRequest {
            width: None,
            height: None,
            min_size: MIN,
            can_position: true,
        }
    }

    fn display(uuid: &str, x: f32, y: f32, w: f32, h: f32) -> DisplayInfo {
        DisplayInfo {
            uuid: Some(uuid.into()),
            bounds: Rect::new(x, y, w, h),
            visible: Rect::new(x, y + 25.0, w, h - 65.0),
        }
    }

    fn frame(x: f32, y: f32, w: f32, h: f32, display: Option<&str>) -> SavedWindowFrame {
        SavedWindowFrame {
            x,
            y,
            width: w,
            height: h,
            state: WindowFrameState::Windowed,
            display: display.map(str::to_owned),
        }
    }

    fn two_screens() -> Vec<DisplayInfo> {
        vec![
            display("left", 0.0, 0.0, 1920.0, 1080.0),
            display("right", 1920.0, 0.0, 2560.0, 1440.0),
        ]
    }

    #[test]
    fn json_round_trip_and_old_prefs_without_frame() {
        let f = SavedWindowFrame {
            state: WindowFrameState::Maximized,
            ..frame(10.0, 20.0, 1200.0, 800.0, Some("abc"))
        };
        let json = serde_json::to_string(&f).unwrap();
        assert!(json.contains("\"state\":\"maximized\""));
        assert_eq!(serde_json::from_str::<SavedWindowFrame>(&json).unwrap(), f);

        let minimal: SavedWindowFrame =
            serde_json::from_str(r#"{"x":1,"y":2,"width":900,"height":600}"#).unwrap();
        assert_eq!(minimal.state, WindowFrameState::Windowed);
        assert_eq!(minimal.display, None);
        let no_display = serde_json::to_string(&frame(0.0, 0.0, 900.0, 600.0, None)).unwrap();
        assert!(!no_display.contains("display"));
    }

    #[test]
    fn prefs_file_keeps_the_frame_and_reads_old_files() {
        let mut prefs = crate::types::PersistedPrefs::default();
        let old = serde_json::to_value(&prefs).unwrap();
        assert!(old.get("window_frame").is_none());
        let parsed: crate::types::PersistedPrefs = serde_json::from_value(old).unwrap();
        assert_eq!(parsed.window_frame, None);

        prefs.window_frame = Some(frame(5.0, 6.0, 1000.0, 700.0, Some("left")));
        let json = serde_json::to_string(&prefs).unwrap();
        let parsed: crate::types::PersistedPrefs = serde_json::from_str(&json).unwrap();
        assert_eq!(parsed.window_frame, prefs.window_frame);
    }

    #[test]
    fn new_rejects_nonsense_bounds() {
        let ok = Rect::new(0.0, 0.0, 900.0, 600.0);
        assert!(SavedWindowFrame::new(ok, WindowFrameState::Windowed, None).is_some());
        for bad in [
            Rect::new(0.0, 0.0, 0.0, 600.0),
            Rect::new(0.0, 0.0, 900.0, -1.0),
            Rect::new(f32::NAN, 0.0, 900.0, 600.0),
            Rect::new(0.0, f32::INFINITY, 900.0, 600.0),
        ] {
            assert!(SavedWindowFrame::new(bad, WindowFrameState::Windowed, None).is_none());
        }
    }

    #[test]
    fn default_size_fits_small_screens_with_a_floor() {
        assert_eq!(default_window_size(None), (1280.0, 780.0));
        assert_eq!(
            default_window_size(Some(&Rect::new(0.0, 0.0, 2560.0, 1440.0))),
            (1320.0, 804.0)
        );
        assert_eq!(
            default_window_size(Some(&Rect::new(0.0, 0.0, 1280.0, 800.0))),
            (1232.0, 704.0)
        );
        assert_eq!(
            default_window_size(Some(&Rect::new(0.0, 0.0, 800.0, 600.0))),
            (960.0, 640.0)
        );
    }

    #[test]
    fn nothing_saved_centres_the_default_size() {
        let plan = plan_window(None, &two_screens(), Some(0), launch());
        assert_eq!(
            plan,
            WindowPlan {
                display: None,
                placement: Placement::Centered {
                    width: 1320.0,
                    height: 804.0
                },
                state: WindowFrameState::Windowed,
                restored: false,
            }
        );
    }

    #[test]
    fn restores_frame_on_the_same_display() {
        let saved = frame(2000.0, 100.0, 1400.0, 900.0, Some("right"));
        let plan = plan_window(Some(&saved), &two_screens(), Some(0), launch());
        assert_eq!(plan.display, Some(1));
        assert_eq!(
            plan.placement,
            Placement::At(Rect::new(2000.0, 100.0, 1400.0, 900.0))
        );
        assert!(plan.restored);
    }

    #[test]
    fn restores_maximized_and_fullscreen_state() {
        for state in [WindowFrameState::Maximized, WindowFrameState::Fullscreen] {
            let saved = SavedWindowFrame {
                state,
                ..frame(100.0, 100.0, 1000.0, 700.0, Some("left"))
            };
            let plan = plan_window(Some(&saved), &two_screens(), Some(0), launch());
            assert_eq!(plan.state, state);
            assert_eq!(plan.display, Some(0));
        }
    }

    #[test]
    fn missing_display_falls_back_to_default() {
        let saved = frame(2000.0, 100.0, 1400.0, 900.0, Some("unplugged"));
        let plan = plan_window(Some(&saved), &two_screens(), Some(0), launch());
        assert!(!plan.restored);
        assert_eq!(plan.display, None);
        assert_eq!(
            plan.placement,
            Placement::Centered {
                width: 1320.0,
                height: 804.0
            }
        );
    }

    #[test]
    fn mostly_off_screen_falls_back_to_default() {
        // Centre is on the left screen but two thirds of the window hang off it.
        let saved = frame(-400.0, 600.0, 1000.0, 900.0, Some("left"));
        let plan = plan_window(Some(&saved), &two_screens(), Some(0), launch());
        assert!(!plan.restored);

        // Entirely off every screen.
        let saved = frame(-5000.0, -5000.0, 1000.0, 700.0, None);
        let plan = plan_window(Some(&saved), &two_screens(), Some(0), launch());
        assert!(!plan.restored);
    }

    #[test]
    fn display_without_uuid_is_matched_by_position() {
        let saved = frame(2100.0, 50.0, 1000.0, 700.0, None);
        let plan = plan_window(Some(&saved), &two_screens(), Some(0), launch());
        assert_eq!(plan.display, Some(1));
        assert!(plan.restored);
    }

    #[test]
    fn straddling_window_opens_on_the_display_holding_its_centre() {
        // Saved as on "left", but its centre (2020, 400) is on "right".
        let saved = frame(1500.0, 50.0, 1040.0, 700.0, Some("left"));
        let plan = plan_window(Some(&saved), &two_screens(), Some(0), launch());
        assert_eq!(plan.display, Some(1));
        assert_eq!(
            plan.placement,
            Placement::At(Rect::new(1500.0, 50.0, 1040.0, 700.0))
        );
    }

    #[test]
    fn size_is_capped_to_display_and_raised_to_minimum() {
        let small = vec![display("laptop", 0.0, 0.0, 1366.0, 768.0)];
        let saved = frame(0.0, 0.0, 2400.0, 1400.0, Some("laptop"));
        let plan = plan_window(Some(&saved), &small, Some(0), launch());
        // Visible area is 1366 × 703.
        assert_eq!(
            plan.placement,
            Placement::At(Rect::new(0.0, 0.0, 1366.0, 703.0))
        );

        let saved = frame(10.0, 10.0, 300.0, 200.0, Some("laptop"));
        let plan = plan_window(Some(&saved), &small, Some(0), launch());
        assert_eq!(
            plan.placement,
            Placement::At(Rect::new(10.0, 10.0, 800.0, 540.0))
        );
    }

    #[test]
    fn title_bar_is_kept_on_screen() {
        let saved = frame(100.0, -80.0, 1000.0, 700.0, Some("left"));
        let plan = plan_window(Some(&saved), &two_screens(), Some(0), launch());
        assert_eq!(
            plan.placement,
            Placement::At(Rect::new(100.0, 0.0, 1000.0, 700.0))
        );
    }

    #[test]
    fn explicit_size_wins_and_opens_a_normal_window() {
        let saved = SavedWindowFrame {
            state: WindowFrameState::Maximized,
            ..frame(100.0, 100.0, 1400.0, 900.0, Some("left"))
        };
        let req = LaunchRequest {
            width: Some(1024.0),
            ..launch()
        };
        let plan = plan_window(Some(&saved), &two_screens(), Some(0), req);
        assert_eq!(plan.state, WindowFrameState::Windowed);
        assert_eq!(
            plan.placement,
            Placement::At(Rect::new(100.0, 100.0, 1024.0, 900.0))
        );

        // Explicit sizes are not clamped, and apply to the fallback too.
        let req = LaunchRequest {
            width: Some(640.0),
            height: Some(400.0),
            ..launch()
        };
        let plan = plan_window(None, &two_screens(), Some(0), req);
        assert_eq!(
            plan.placement,
            Placement::Centered {
                width: 640.0,
                height: 400.0
            }
        );
    }

    #[test]
    fn without_positioning_only_the_size_is_restored() {
        let req = LaunchRequest {
            can_position: false,
            ..launch()
        };
        // Wayland reports a meaningless origin; it must not trigger the off-screen fallback.
        let saved = SavedWindowFrame {
            state: WindowFrameState::Maximized,
            ..frame(0.0, 0.0, 1500.0, 950.0, Some("right"))
        };
        let plan = plan_window(Some(&saved), &two_screens(), Some(0), req);
        assert_eq!(plan.display, Some(1));
        assert_eq!(
            plan.placement,
            Placement::Centered {
                width: 1500.0,
                height: 950.0
            }
        );
        assert_eq!(plan.state, WindowFrameState::Maximized);
        assert!(plan.restored);
    }

    #[test]
    fn no_displays_reported_uses_default() {
        let saved = frame(100.0, 100.0, 1000.0, 700.0, None);
        let plan = plan_window(Some(&saved), &[], None, launch());
        assert!(!plan.restored);
        assert_eq!(
            plan.placement,
            Placement::Centered {
                width: 1280.0,
                height: 780.0
            }
        );
    }

    #[test]
    fn demo_and_automation_disable_the_saved_frame() {
        assert!(window_frame_disabled(true, None));
        assert!(!window_frame_disabled(false, None));
        assert!(!window_frame_disabled(false, Some("")));
        assert!(!window_frame_disabled(false, Some("0")));
        assert!(!window_frame_disabled(false, Some("False")));
        assert!(window_frame_disabled(false, Some("1")));
        assert!(window_frame_disabled(false, Some("yes")));
    }
}
