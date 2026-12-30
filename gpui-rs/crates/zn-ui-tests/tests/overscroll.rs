//! Headless end-to-end test for the elastic overscroll of the item list.
//!
//! A throwaway library of 1,500 items is shown in the real `ItemsPaneView`. The test scrolls to the
//! end of the list, keeps scrolling with the wheel, sees the rows stretch, lets the frames run and
//! sees the stretch go back to zero while the list's real scroll position never moved.
//! `data/library.sqlite` is never touched.

use std::time::Duration;

use gpui::{
    point, px, size, AppContext as _, Entity, IntoElement, Modifiers, MouseButton, Pixels, Point,
    ScrollDelta, ScrollEvent, TestAppContext, TouchPhase, VisualTestContext,
};
use zn_ui_list::ItemsPaneView;
use zn_ui_reader::{controls::ScrollMode, ReaderView};
use zn_ui_state::{AppState, ViewMode};
use zn_test_fixtures::{find_repo_demo_pdf, EnvIsolationGuard, TempLibraryFixture};
use zn_ui_tests::seed_large_library;
use zn_ui_theme::MAX_STRETCH;

const ITEMS: usize = 300;
const FRAME: Duration = Duration::from_millis(16);

struct Rig<'a> {
    cx: &'a mut VisualTestContext,
    view: Entity<ItemsPaneView>,
    state: Entity<AppState>,
    _fixture: TempLibraryFixture,
    _env: EnvIsolationGuard,
}

fn rig<'a>(cx: &'a mut TestAppContext, mode: ViewMode) -> Rig<'a> {
    let fixture = seed_large_library(ITEMS).expect("seed temp library");
    let env = EnvIsolationGuard::enter(Some(&fixture));
    let app_state =
        AppState::open(Some(fixture.db_path_str().unwrap().to_owned()), false).expect("open");
    cx.update(|cx| cx.set_global(app_state.build_theme_tokens()));
    let state = cx.update(|cx| cx.new(|_| app_state));
    let st = state.clone();
    let (view, vcx) = cx.add_window_view(move |_, cx| ItemsPaneView::new(st, cx));
    let mut r = Rig {
        cx: vcx,
        view,
        state,
        _fixture: fixture,
        _env: env,
    };
    r.wait_for_full_load();
    r.state.update(r.cx, |st, cx| {
        st.view_mode = mode;
        cx.notify();
    });
    r.settle();
    r
}

impl Rig<'_> {
    fn wait_for_full_load(&mut self) {
        let deadline = std::time::Instant::now() + Duration::from_secs(30);
        loop {
            self.state
                .update(self.cx, |st, cx| st.poll_service_events(cx));
            let (loaded, total) = self.cx.read(|cx| {
                let st = self.state.read(cx);
                (st.items.len() as i64, st.total_items)
            });
            if total > 0 && loaded == total {
                return;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "list never finished loading: {loaded} of {total}"
            );
            std::thread::sleep(Duration::from_millis(25));
        }
    }

    fn redraw(&mut self) {
        let v = self.view.clone();
        self.cx.draw(
            point(px(0.), px(0.)),
            size(px(1000.), px(800.)),
            move |_, _| v.into_element(),
        );
    }

    /// Let timers run and draw twice (the first frame measures the rows, the second places them).
    fn settle(&mut self) {
        self.cx.executor().advance_clock(Duration::from_millis(50));
        self.cx.run_until_parked();
        self.redraw();
        self.redraw();
    }

    /// One frame of animation: the clock moves 16 ms and the list draws.
    fn frame(&mut self) {
        self.cx.executor().advance_clock(FRAME);
        self.redraw();
    }

    fn wheel(&mut self, dy: f32) {
        self.cx.simulate_event(ScrollEvent {
            position: point(px(400.), px(400.)),
            delta: ScrollDelta::Pixels(point(px(0.), px(dy))),
            modifiers: Modifiers::default(),
            touch_phase: TouchPhase::Moved,
            ..Default::default()
        });
    }

    fn stretch(&self) -> f32 {
        self.cx.read(|cx| self.view.read(cx).overscroll_stretch())
    }

    fn fraction(&self) -> f32 {
        self.cx
            .read(|cx| self.view.read(cx).scroll_fraction())
            .expect("scroll position")
    }

    fn at_end(&self, mode: ViewMode) -> bool {
        self.cx.read(|cx| match mode {
            ViewMode::Cards => self.view.read(cx).last_card_row_visible(),
            ViewMode::Table => self.view.read(cx).table_scrolled_to_end(),
        })
    }

    /// Wheel the list to its very end. Wheel steps that are not past an edge scroll normally.
    fn scroll_to_end(&mut self, mode: ViewMode) {
        for _ in 0..200 {
            if self.at_end(mode) {
                return;
            }
            self.wheel(-20_000.);
            self.settle();
        }
        panic!("never reached the end of the list");
    }

    fn table_top(&self) -> f32 {
        self.cx
            .read(|cx| f32::from(self.view.read(cx).table_viewport_bounds().origin.y))
    }

    /// Run frames until the stretch is gone. Returns the stretch after each frame.
    fn run_until_settled(&mut self) -> Vec<f32> {
        let mut seen = Vec::new();
        for _ in 0..120 {
            self.frame();
            seen.push(self.stretch());
            if self.stretch() == 0.0 {
                return seen;
            }
        }
        panic!("the stretch never settled: {seen:?}");
    }
}

fn stretch_past_the_end_then_settle(cx: &mut TestAppContext, mode: ViewMode) {
    let mut r = rig(cx, mode);
    r.scroll_to_end(mode);
    assert_eq!(r.stretch(), 0.0, "scrolling up to the end is not a stretch");
    let rest_top = r.table_top();
    let at_rest = r.fraction();
    assert!(at_rest > 0.99, "at the end of the list, got {at_rest}");

    // More wheel past the end: the rows stretch upwards (negative), a little at a time.
    r.wheel(-40.);
    r.redraw();
    let first = r.stretch();
    assert!(first < 0.0, "stretched past the bottom, got {first}");
    for _ in 0..6 {
        r.wheel(-40.);
    }
    r.redraw();
    let pulled = r.stretch();
    assert!(
        pulled < first,
        "more wheel stretches further ({first} -> {pulled})"
    );
    assert!(
        pulled.abs() < MAX_STRETCH,
        "the stretch is capped, got {pulled}"
    );
    assert!(
        pulled.abs() - first.abs() < 6.0 * first.abs(),
        "resistance grows: {first} px for the first 40 px of wheel, {pulled} px for 280"
    );

    // The rows really are drawn shifted; the list's own scroll position did not move.
    if mode == ViewMode::Table {
        let shift = r.table_top() - rest_top;
        assert!(
            (shift - pulled).abs() < 1.0,
            "table drawn {shift} px up, stretch {pulled}"
        );
    }
    assert_eq!(
        r.fraction(),
        at_rest,
        "the real scroll position is untouched while stretched"
    );
    assert!(r.at_end(mode), "still at the end");

    // The wheel stops: it springs back smoothly, only ever getting smaller, and ends at zero.
    let mut prev = pulled.abs();
    let seen = r.run_until_settled();
    for s in &seen {
        assert!(*s <= 0.0, "crossed to the other side: {seen:?}");
        assert!(
            s.abs() <= prev + 0.01,
            "grew while springing back: {seen:?}"
        );
        prev = s.abs();
    }
    assert!(
        seen.len() >= 8,
        "it snapped instead of springing: {} frames",
        seen.len()
    );
    assert!(seen.len() < 60, "it took {} frames", seen.len());
    assert_eq!(r.stretch(), 0.0);
    assert_eq!(
        r.fraction(),
        at_rest,
        "the real scroll position is unchanged after the spring-back"
    );
    assert!(r.at_end(mode));
    if mode == ViewMode::Table {
        assert!(
            (r.table_top() - rest_top).abs() < 0.01,
            "rows are back in place"
        );
    }
}

#[gpui::test]
fn the_card_list_stretches_past_its_end_and_springs_back(cx: &mut TestAppContext) {
    stretch_past_the_end_then_settle(cx, ViewMode::Cards);
}

#[gpui::test]
fn the_table_stretches_past_its_end_and_springs_back(cx: &mut TestAppContext) {
    stretch_past_the_end_then_settle(cx, ViewMode::Table);
}

#[gpui::test]
fn at_the_top_the_wheel_stretches_down_and_scrolling_back_relaxes_it(cx: &mut TestAppContext) {
    let mut r = rig(cx, ViewMode::Cards);
    assert_eq!(r.fraction(), 0.0);

    // Wheel up at the top: the rows are pulled down.
    r.wheel(60.);
    r.redraw();
    let pulled = r.stretch();
    assert!(pulled > 0.0 && pulled < MAX_STRETCH, "got {pulled}");
    assert_eq!(r.fraction(), 0.0);

    // The other way relaxes the stretch first; the list itself does not move yet.
    r.wheel(-30.);
    r.redraw();
    let relaxed = r.stretch();
    assert!(relaxed < pulled && relaxed > 0.0, "{pulled} -> {relaxed}");
    assert_eq!(
        r.fraction(),
        0.0,
        "relaxing the stretch does not scroll the list"
    );
    r.wheel(-2000.);
    r.redraw();
    assert_eq!(r.stretch(), 0.0, "never flips to the other side");
    assert_eq!(r.fraction(), 0.0);

    // With the stretch gone, wheeling down scrolls the list as before.
    r.wheel(-300.);
    r.settle();
    assert!(r.fraction() > 0.0, "the list scrolls normally");
    assert_eq!(r.stretch(), 0.0);
}

#[gpui::test]
fn a_click_springs_the_stretch_back_at_once(cx: &mut TestAppContext) {
    let mut r = rig(cx, ViewMode::Cards);
    r.wheel(80.);
    r.redraw();
    let pulled = r.stretch();
    assert!(pulled > 0.0);
    // Without a click the stretch would hold for a moment: after one frame it is unchanged.
    r.frame();
    assert_eq!(r.stretch(), pulled, "held while the wheel was just used");

    r.cx.simulate_mouse_down(
        point(px(400.), px(400.)),
        MouseButton::Left,
        Modifiers::default(),
    );
    r.cx.simulate_mouse_up(
        point(px(400.), px(400.)),
        MouseButton::Left,
        Modifiers::default(),
    );
    r.frame();
    r.frame();
    assert!(r.stretch() < pulled, "the click started the spring-back");
    r.run_until_settled();
}

#[gpui::test]
fn turning_elastic_scrolling_off_stops_the_stretch(cx: &mut TestAppContext) {
    let mut r = rig(cx, ViewMode::Cards);
    r.state.update(r.cx, |st, cx| {
        st.elastic_scrolling = false;
        cx.notify();
    });
    r.settle();
    r.wheel(80.);
    r.redraw();
    assert_eq!(r.stretch(), 0.0, "no stretch with the setting off");
    assert_eq!(r.fraction(), 0.0);

    r.state.update(r.cx, |st, cx| {
        st.elastic_scrolling = true;
        cx.notify();
    });
    r.settle();
    r.wheel(80.);
    r.redraw();
    assert!(r.stretch() > 0.0, "and back with it on");

    // Turning it off while stretched drops the stretch on the next frame.
    r.state.update(r.cx, |st, cx| {
        st.elastic_scrolling = false;
        cx.notify();
    });
    r.redraw();
    assert_eq!(r.stretch(), 0.0);
}

#[gpui::test]
fn browser_style_phaseless_inertia_and_slow_frames_still_spring_back_fast(
    cx: &mut TestAppContext,
) {
    let mut r = rig(cx, ViewMode::Cards);
    assert_eq!(r.fraction(), 0.0);

    // Simulate a browser touchpad flick (TouchPhase::Moved only) at the top edge, followed by
    // a 1.2 s exponentially decaying inertial wheel tail.
    for dy in [14.0_f32, 26.0, 36.0] {
        r.wheel(dy);
        r.frame();
    }
    assert!(r.stretch() > 5.0, "stretched by flick: {}", r.stretch());

    let mut dy = 31.0_f32;
    let mut settled_ms = None;
    for step in 1..=75 {
        r.wheel(dy);
        r.frame();
        dy = (dy * 0.88).max(1.0);
        if r.stretch() == 0.0 && settled_ms.is_none() {
            settled_ms = Some(step * 16);
        }
    }
    let ms = settled_ms.expect("stretch must settle even while browser inertia tail keeps firing");
    assert!(ms <= 550, "browser inertia return took {ms} ms (> 550 ms)");
    assert_eq!(r.stretch(), 0.0);

    // Slow frames (100 ms each, as on a loaded WASM/WebGL page) must still settle within
    // real wall-clock budget instead of stretching into slow motion.
    r.cx.executor().advance_clock(Duration::from_millis(200));
    r.wheel(120.0);
    r.redraw();
    assert!(r.stretch() > 5.0);
    let mut wall_ms = 0;
    for _ in 0..10 {
        r.cx.executor().advance_clock(Duration::from_millis(100));
        r.redraw();
        wall_ms += 100;
        if r.stretch() == 0.0 {
            break;
        }
    }
    assert_eq!(r.stretch(), 0.0);
    assert!(
        wall_ms <= 500,
        "100 ms frames took {wall_ms} ms wall-clock to settle (> 500 ms)"
    );
}

fn phaseless_flick_coasts_and_cancels_on_click(cx: &mut TestAppContext, mode: ViewMode) {
    let mut r = rig(cx, mode);
    assert_eq!(r.fraction(), 0.0);

    // Move away from the top edge, then perform a 6-frame phaseless downward flick (~1500 px/s).
    for _ in 0..6 {
        r.wheel(-24.0);
        r.frame();
    }
    let at_lift = r.fraction();
    assert!(at_lift > 0.0, "initial flick must scroll the list");

    // Lift fingers: advance frames without sending more wheel events; list must coast smoothly.
    let mut coasted_frames = 0usize;
    let mut prev = at_lift;
    for _ in 0..12 {
        r.frame();
        let cur = r.fraction();
        if cur > prev + 1e-5 {
            coasted_frames += 1;
            prev = cur;
        }
    }
    assert!(
        coasted_frames >= 4,
        "{mode:?}: expected list to coast after finger lift, got {coasted_frames} moving frames (at_lift={at_lift}, after={prev})"
    );
    assert!(
        r.cx.read(|cx| r.view.read(cx).is_scroll_coasting()),
        "{mode:?}: expected inertia to still be coasting"
    );

    // A click cancels coasting immediately.
    r.cx.simulate_mouse_down(
        point(px(400.), px(400.)),
        MouseButton::Left,
        Modifiers::default(),
    );
    r.cx.simulate_mouse_up(
        point(px(400.), px(400.)),
        MouseButton::Left,
        Modifiers::default(),
    );
    r.redraw();
    assert!(
        !r.cx.read(|cx| r.view.read(cx).is_scroll_coasting()),
        "{mode:?}: click must cancel coasting immediately"
    );
    let stopped_at = r.fraction();
    for _ in 0..5 {
        r.frame();
    }
    assert!(
        (r.fraction() - stopped_at).abs() < 1e-5,
        "{mode:?}: list kept moving after click cancel ({stopped_at} -> {})",
        r.fraction()
    );
}

#[gpui::test]
fn card_list_phaseless_flick_coasts_and_cancels_on_click(cx: &mut TestAppContext) {
    phaseless_flick_coasts_and_cancels_on_click(cx, ViewMode::Cards);
}

#[gpui::test]
fn table_list_phaseless_flick_coasts_and_cancels_on_click(cx: &mut TestAppContext) {
    phaseless_flick_coasts_and_cancels_on_click(cx, ViewMode::Table);
}

#[gpui::test]
fn native_phased_scroll_never_triggers_synthetic_list_inertia(cx: &mut TestAppContext) {
    let mut r = rig(cx, ViewMode::Cards);
    let send = |r: &mut Rig<'_>, dy: f32, phase: TouchPhase| {
        r.cx.simulate_event(ScrollEvent {
            position: point(px(400.), px(400.)),
            delta: ScrollDelta::Pixels(point(px(0.), px(dy))),
            modifiers: Modifiers::default(),
            touch_phase: phase,
            ..Default::default()
        });
    };
    send(&mut r, -24.0, TouchPhase::Started);
    r.frame();
    for _ in 0..5 {
        send(&mut r, -24.0, TouchPhase::Moved);
        r.frame();
    }
    send(&mut r, 0.0, TouchPhase::Ended);
    r.redraw();
    let at_end = r.fraction();
    for _ in 0..10 {
        r.frame();
    }
    assert!(
        !r.cx.read(|cx| r.view.read(cx).is_scroll_coasting()),
        "native phased gesture must never activate synthetic coasting"
    );
    assert!(
        (r.fraction() - at_end).abs() < 1e-5,
        "list moved after native TouchPhase::Ended without momentum events ({at_end} -> {})",
        r.fraction()
    );
}

struct ReaderElasticRig<'a> {
    cx: &'a mut VisualTestContext,
    reader: Entity<ReaderView>,
    state: Entity<AppState>,
    _fixture: TempLibraryFixture,
    _env: EnvIsolationGuard,
}

fn open_reader_elastic_rig<'a>(cx: &'a mut TestAppContext, label: &str) -> ReaderElasticRig<'a> {
    let fixture = TempLibraryFixture::empty(label).expect("temp library fixture");
    let env = EnvIsolationGuard::enter(Some(&fixture));
    let pdf_path = find_repo_demo_pdf()
        .expect("demo-article.pdf must exist in the repository")
        .to_string_lossy()
        .into_owned();

    cx.executor().allow_parking();
    let app_state = AppState::open(Some(fixture.db_path_str().unwrap().to_owned()), false)
        .expect("open temp library");
    cx.update(|cx| cx.set_global(app_state.build_theme_tokens()));
    let state = cx.update(|cx| cx.new(|_| app_state));
    let st = state.clone();
    let (reader, vcx) = cx.add_window_view(move |_, cx| {
        ReaderView::new(
            format!("ATT_ELASTIC_{label}"),
            "Demo Elastic Article".to_owned(),
            Some(pdf_path),
            st,
            cx,
        )
    });
    // The test window defaults to a pixel density of 2.0 (~4x the page raster). Stretch and
    // scroll offsets are logical pixels, so this rig runs at 1.0.
    vcx.simulate_scale_factor_change(1.0);
    vcx.simulate_resize(size(px(1000.), px(720.)));

    for _ in 0..80 {
        vcx.run_until_parked();
        if vcx.read(|cx| reader.read(cx).is_ready_for_test()) {
            break;
        }
        vcx.executor().advance_clock(Duration::from_millis(100));
    }
    assert!(
        vcx.read(|cx| reader.read(cx).is_ready_for_test()),
        "demo PDF should finish loading"
    );

    reader.update(vcx, |v, cx| {
        v.set_reading_view(false, cx);
        v.set_sidebar_open_for_test(false, cx);
    });

    let mut rig = ReaderElasticRig {
        cx: vcx,
        reader,
        state,
        _fixture: fixture,
        _env: env,
    };
    rig.draw_frame();
    // Hiding the sidebar widens FitWidth zoom and triggers zoom_anchor_scroll; return cleanly to top.
    rig.reader
        .update(rig.cx, |v, cx| v.set_canvas_scroll_y_for_test(0.0, cx));
    rig.draw_frame();
    rig
}

impl ReaderElasticRig<'_> {
    fn draw_frame(&mut self) {
        self.cx.update(|window, cx| {
            window.refresh();
            let clear = window.draw(cx);
            clear.clear(cx);
        });
        self.cx.run_until_parked();
    }

    fn frame(&mut self) {
        self.cx.executor().advance_clock(FRAME);
        self.draw_frame();
    }

    fn wheel_at(&mut self, pos: Point<Pixels>, dy: f32, modifiers: Modifiers) {
        self.cx.simulate_event(ScrollEvent {
            position: pos,
            delta: ScrollDelta::Pixels(point(px(0.), px(dy))),
            modifiers,
            touch_phase: TouchPhase::Moved,
            ..Default::default()
        });
    }

    fn pdf_center(&self) -> Point<Pixels> {
        self.cx
            .read(|cx| self.reader.read(cx).canvas_scroll_bounds_for_test().center())
    }

    fn reading_center(&self) -> Point<Pixels> {
        self.cx
            .read(|cx| self.reader.read(cx).reading_scroll_bounds_for_test().center())
    }

    fn pdf_stretch(&self) -> f32 {
        self.cx
            .read(|cx| self.reader.read(cx).pdf_overscroll_stretch_for_test())
    }

    fn reading_stretch(&self) -> f32 {
        self.cx
            .read(|cx| self.reader.read(cx).reading_overscroll_stretch_for_test())
    }

    fn pdf_scroll_y(&self) -> f32 {
        self.cx
            .read(|cx| self.reader.read(cx).canvas_scroll_offset_for_test().1)
    }

    fn pdf_max_y(&self) -> f32 {
        self.cx
            .read(|cx| self.reader.read(cx).canvas_scroll_max_y_for_test())
    }

    fn reading_scroll_y(&self) -> f32 {
        self.cx
            .read(|cx| self.reader.read(cx).reading_scroll_y_for_test())
    }

    fn reading_max_y(&self) -> f32 {
        self.cx
            .read(|cx| self.reader.read(cx).reading_scroll_max_y_for_test())
    }

    fn enter_reading_view(&mut self) {
        self.reader.update(self.cx, |v, cx| v.set_reading_view(true, cx));
        for _ in 0..80 {
            self.cx.executor().advance_clock(Duration::from_millis(50));
            self.draw_frame();
            if self.reading_max_y() > 100.0 {
                break;
            }
        }
        assert!(
            self.reading_max_y() > 100.0,
            "Reading View should overflow vertically, got max_y={}",
            self.reading_max_y()
        );
        self.reader
            .update(self.cx, |v, cx| v.set_reading_scroll_y_for_test(0.0, cx));
        self.draw_frame();
    }

    fn run_pdf_until_settled(&mut self) -> Vec<f32> {
        let mut seen = Vec::new();
        for _ in 0..120 {
            self.frame();
            let s = self.pdf_stretch();
            seen.push(s);
            if s == 0.0 {
                return seen;
            }
        }
        panic!("PDF reader elastic stretch never settled: {seen:?}");
    }

    fn run_reading_until_settled(&mut self) -> Vec<f32> {
        let mut seen = Vec::new();
        for _ in 0..120 {
            self.frame();
            let s = self.reading_stretch();
            seen.push(s);
            if s == 0.0 {
                return seen;
            }
        }
        panic!("Reading View elastic stretch never settled: {seen:?}");
    }
}

#[gpui::test]
fn pdf_reader_overscrolls_at_top_and_bottom_and_springs_back(cx: &mut TestAppContext) {
    let mut r = open_reader_elastic_rig(cx, "pdf_top_bottom");
    let max_y = r.pdf_max_y();
    assert!(max_y > 200.0, "PDF canvas must overflow vertically, got {max_y}");
    assert_eq!(r.pdf_scroll_y(), 0.0);
    assert_eq!(r.pdf_stretch(), 0.0);

    let rest_top = f32::from(
        r.cx.read(|cx| r.reader.read(cx).canvas_scroll_bounds_for_test().origin.y),
    );
    let pos = r.pdf_center();

    // Overscroll past top edge: stretches downward (positive) without moving real scroll offset.
    for _ in 0..4 {
        r.wheel_at(pos, 60.0, Modifiers::default());
    }
    r.draw_frame();
    let pulled_top = r.pdf_stretch();
    assert!(
        pulled_top > 5.0 && pulled_top < MAX_STRETCH,
        "expected visible top stretch, got {pulled_top}"
    );
    assert_eq!(r.pdf_scroll_y(), 0.0, "real PDF scroll offset must stay at top");
    let shifted_top = f32::from(
        r.cx.read(|cx| r.reader.read(cx).canvas_scroll_bounds_for_test().origin.y),
    );
    assert!(
        ((shifted_top - rest_top) - pulled_top).abs() < 1.5,
        "PDF canvas should shift by stretch ({} vs {pulled_top})",
        shifted_top - rest_top
    );

    // Let frames run: springs back smoothly to 0.
    let mut prev = pulled_top;
    let seen = r.run_pdf_until_settled();
    for s in &seen {
        assert!(*s >= 0.0, "top spring-back crossed zero: {seen:?}");
        assert!(*s <= prev + 0.01, "top spring-back grew: {seen:?}");
        prev = *s;
    }
    assert!(seen.len() >= 6, "top spring-back snapped instead of animating");
    assert_eq!(r.pdf_stretch(), 0.0);
    assert_eq!(r.pdf_scroll_y(), 0.0);

    // Jump to bottom edge and overscroll past the end.
    r.reader
        .update(r.cx, |v, cx| v.set_canvas_scroll_y_for_test(max_y, cx));
    r.draw_frame();
    let at_bottom = r.pdf_scroll_y();
    assert!(
        (at_bottom - max_y).abs() < 2.0,
        "expected PDF at bottom ({max_y}), got {at_bottom}"
    );
    let pos = r.pdf_center();
    for _ in 0..4 {
        r.wheel_at(pos, -60.0, Modifiers::default());
    }
    r.draw_frame();
    let pulled_bottom = r.pdf_stretch();
    assert!(
        pulled_bottom < -5.0 && pulled_bottom.abs() < MAX_STRETCH,
        "expected visible bottom stretch, got {pulled_bottom}"
    );
    assert!(
        (r.pdf_scroll_y() - at_bottom).abs() < 0.5,
        "real PDF scroll offset must stay pinned at bottom"
    );

    let mut prev = pulled_bottom.abs();
    let seen = r.run_pdf_until_settled();
    for s in &seen {
        assert!(*s <= 0.0, "bottom spring-back crossed zero: {seen:?}");
        assert!(s.abs() <= prev + 0.01, "bottom spring-back grew: {seen:?}");
        prev = s.abs();
    }
    assert_eq!(r.pdf_stretch(), 0.0);

    // Horizontal mode disables vertical elastic stretch cleanly.
    r.reader.update(r.cx, |v, cx| {
        v.set_scroll_mode_for_test(ScrollMode::Horizontal, cx);
    });
    r.draw_frame();
    let pos = r.pdf_center();
    r.wheel_at(pos, 80.0, Modifiers::default());
    r.draw_frame();
    assert_eq!(
        r.pdf_stretch(),
        0.0,
        "horizontal scroll mode must not apply vertical elastic stretch"
    );

    // Programmatic page jump resets an active vertical stretch immediately.
    r.reader.update(r.cx, |v, cx| {
        v.set_scroll_mode_for_test(ScrollMode::Vertical, cx);
        v.go_to_page(0, cx);
    });
    r.draw_frame();
    let pos = r.pdf_center();
    r.wheel_at(pos, 80.0, Modifiers::default());
    r.draw_frame();
    assert!(r.pdf_stretch() > 0.0);
    r.reader.update(r.cx, |v, cx| v.go_to_page(1, cx));
    assert_eq!(
        r.pdf_stretch(),
        0.0,
        "programmatic page jump must cancel elastic stretch immediately"
    );
}

#[gpui::test]
fn reading_view_overscrolls_at_top_and_bottom_and_springs_back(cx: &mut TestAppContext) {
    let mut r = open_reader_elastic_rig(cx, "reading_top_bottom");
    r.enter_reading_view();

    let max_y = r.reading_max_y();
    assert_eq!(r.reading_scroll_y(), 0.0);
    assert_eq!(r.reading_stretch(), 0.0);

    let rest_top = f32::from(
        r.cx.read(|cx| r.reader.read(cx).reading_scroll_bounds_for_test().origin.y),
    );
    let pos = r.reading_center();

    // Overscroll past top edge in Reading View.
    for _ in 0..4 {
        r.wheel_at(pos, 60.0, Modifiers::default());
    }
    r.draw_frame();
    let pulled_top = r.reading_stretch();
    assert!(
        pulled_top > 5.0 && pulled_top < MAX_STRETCH,
        "expected visible Reading View top stretch, got {pulled_top}"
    );
    assert_eq!(r.reading_scroll_y(), 0.0);
    let shifted_top = f32::from(
        r.cx.read(|cx| r.reader.read(cx).reading_scroll_bounds_for_test().origin.y),
    );
    assert!(
        ((shifted_top - rest_top) - pulled_top).abs() < 1.5,
        "Reading View canvas should shift by stretch ({} vs {pulled_top})",
        shifted_top - rest_top
    );

    let mut prev = pulled_top;
    let seen = r.run_reading_until_settled();
    for s in &seen {
        assert!(*s >= 0.0, "Reading View top spring-back crossed zero: {seen:?}");
        assert!(*s <= prev + 0.01, "Reading View top spring-back grew: {seen:?}");
        prev = *s;
    }
    assert!(seen.len() >= 6, "Reading View top spring-back snapped");
    assert_eq!(r.reading_stretch(), 0.0);

    // Jump to bottom edge and overscroll past bottom.
    r.reader
        .update(r.cx, |v, cx| v.set_reading_scroll_y_for_test(max_y, cx));
    r.draw_frame();
    let at_bottom = r.reading_scroll_y();
    let updated_max = r.reading_max_y();
    // Virtualized height measurement may refine max_y after jumping to the bottom; snap once more.
    if (updated_max - at_bottom).abs() > 1.0 {
        r.reader
            .update(r.cx, |v, cx| v.set_reading_scroll_y_for_test(updated_max, cx));
        r.draw_frame();
    }
    let at_bottom = r.reading_scroll_y();
    let pos = r.reading_center();
    for _ in 0..4 {
        r.wheel_at(pos, -60.0, Modifiers::default());
    }
    r.draw_frame();
    let pulled_bottom = r.reading_stretch();
    assert!(
        pulled_bottom < -5.0 && pulled_bottom.abs() < MAX_STRETCH,
        "expected visible Reading View bottom stretch, got {pulled_bottom}"
    );
    assert!(
        (r.reading_scroll_y() - at_bottom).abs() < 0.5,
        "real Reading View scroll offset must stay pinned at bottom"
    );

    let mut prev = pulled_bottom.abs();
    let seen = r.run_reading_until_settled();
    for s in &seen {
        assert!(*s <= 0.0, "Reading View bottom spring-back crossed zero: {seen:?}");
        assert!(s.abs() <= prev + 0.01, "Reading View bottom spring-back grew: {seen:?}");
        prev = s.abs();
    }
    assert_eq!(r.reading_stretch(), 0.0);
}

#[gpui::test]
fn ctrl_wheel_zoom_in_pdf_reader_and_reading_view_never_triggers_elastic_stretch(
    cx: &mut TestAppContext,
) {
    let mut r = open_reader_elastic_rig(cx, "ctrl_wheel_no_stretch");

    // 1. PDF Reader: Ctrl+wheel and Cmd+wheel zoom at the top edge must zoom and never stretch.
    let zoom_before = r.cx.read(|cx| r.reader.read(cx).effective_zoom_for_test());
    let pos = r.pdf_center();
    r.wheel_at(pos, 60.0, Modifiers::control());
    r.draw_frame();
    let zoom_after = r.cx.read(|cx| r.reader.read(cx).effective_zoom_for_test());
    assert!(
        zoom_after > zoom_before,
        "Ctrl+wheel should zoom PDF ({zoom_before} -> {zoom_after})"
    );
    assert_eq!(
        r.pdf_stretch(),
        0.0,
        "Ctrl+wheel zoom in PDF Reader must not trigger elastic stretch"
    );

    r.wheel_at(pos, 60.0, Modifiers::command());
    r.draw_frame();
    assert_eq!(
        r.pdf_stretch(),
        0.0,
        "Cmd+wheel zoom in PDF Reader must not trigger elastic stretch"
    );

    // An active PDF stretch is also cancelled immediately when Ctrl+wheel zoom arrives.
    // Snap back to top first because zooming in above shifted the anchored scroll offset.
    r.reader
        .update(r.cx, |v, cx| v.set_canvas_scroll_y_for_test(0.0, cx));
    r.draw_frame();
    let pos = r.pdf_center();
    r.wheel_at(pos, 80.0, Modifiers::default());
    r.draw_frame();
    assert!(r.pdf_stretch() > 0.0);
    r.wheel_at(pos, 60.0, Modifiers::control());
    r.draw_frame();
    assert_eq!(
        r.pdf_stretch(),
        0.0,
        "Ctrl+wheel zoom must cancel any existing PDF stretch"
    );

    // 2. Reading View: Ctrl+wheel and Cmd+wheel font zoom at the top edge must never stretch.
    r.enter_reading_view();
    let font_before = r.cx.read(|cx| r.reader.read(cx).reading_font_size_for_test());
    let pos = r.reading_center();
    r.wheel_at(pos, 60.0, Modifiers::control());
    r.draw_frame();
    let font_after = r.cx.read(|cx| r.reader.read(cx).reading_font_size_for_test());
    assert!(
        font_after > font_before,
        "Ctrl+wheel should scale Reading View font ({font_before} -> {font_after})"
    );
    assert_eq!(
        r.reading_stretch(),
        0.0,
        "Ctrl+wheel zoom in Reading View must not trigger elastic stretch"
    );

    r.wheel_at(pos, 60.0, Modifiers::command());
    r.draw_frame();
    assert_eq!(
        r.reading_stretch(),
        0.0,
        "Cmd+wheel zoom in Reading View must not trigger elastic stretch"
    );
}

#[gpui::test]
fn reader_elastic_stretch_respects_preference_and_reduce_motion(cx: &mut TestAppContext) {
    let mut r = open_reader_elastic_rig(cx, "pref_and_reduce_motion");

    // --- PDF Reader ---
    r.state.update(r.cx, |st, cx| {
        st.elastic_scrolling = false;
        cx.notify();
    });
    r.draw_frame();
    let pos = r.pdf_center();
    r.wheel_at(pos, 80.0, Modifiers::default());
    r.draw_frame();
    assert_eq!(
        r.pdf_stretch(),
        0.0,
        "PDF stretch must stay 0 when elastic_scrolling = false"
    );

    r.state.update(r.cx, |st, cx| {
        st.elastic_scrolling = true;
        cx.notify();
    });
    r.draw_frame();
    r.wheel_at(pos, 80.0, Modifiers::default());
    r.draw_frame();
    assert!(r.pdf_stretch() > 0.0, "PDF stretches when re-enabled");

    // Turning reduce_motion on drops the stretch and suppresses further stretches.
    r.cx.update(|_, cx| cx.set_reduce_motion(true));
    r.draw_frame();
    assert_eq!(
        r.pdf_stretch(),
        0.0,
        "reduce_motion = true must immediately drop active PDF stretch"
    );
    r.wheel_at(pos, 80.0, Modifiers::default());
    r.draw_frame();
    assert_eq!(
        r.pdf_stretch(),
        0.0,
        "reduce_motion = true must prevent new PDF stretch"
    );
    r.cx.update(|_, cx| cx.set_reduce_motion(false));
    r.draw_frame();

    // --- Reading View ---
    r.enter_reading_view();
    let pos = r.reading_center();
    r.state.update(r.cx, |st, cx| {
        st.elastic_scrolling = false;
        cx.notify();
    });
    r.draw_frame();
    r.wheel_at(pos, 80.0, Modifiers::default());
    r.draw_frame();
    assert_eq!(
        r.reading_stretch(),
        0.0,
        "Reading View stretch must stay 0 when elastic_scrolling = false"
    );

    r.state.update(r.cx, |st, cx| {
        st.elastic_scrolling = true;
        cx.notify();
    });
    r.draw_frame();
    r.wheel_at(pos, 80.0, Modifiers::default());
    r.draw_frame();
    assert!(
        r.reading_stretch() > 0.0,
        "Reading View stretches when re-enabled"
    );

    r.cx.update(|_, cx| cx.set_reduce_motion(true));
    r.draw_frame();
    assert_eq!(
        r.reading_stretch(),
        0.0,
        "reduce_motion = true must immediately drop active Reading View stretch"
    );
    r.wheel_at(pos, 80.0, Modifiers::default());
    r.draw_frame();
    assert_eq!(
        r.reading_stretch(),
        0.0,
        "reduce_motion = true must prevent new Reading View stretch"
    );
    r.cx.update(|_, cx| cx.set_reduce_motion(false));
}
