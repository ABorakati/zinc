//! Headless end-to-end test for the item list's draggable scrollbar and its group label.
//!
//! A throwaway library of 1,500 items is grouped by year (21 groups, newest first or oldest first
//! as the app sorts them) and the real `ItemsPaneView` is mounted in a GPUI test window. The test
//! presses the thumb with the mouse, drags it to the middle and then to the bottom, and checks the
//! list followed, the last group can be reached, and the label beside the thumb names the group at
//! the top of the view. `data/library.sqlite` is never touched.

use std::time::{Duration, Instant};

use gpui::{
    AppContext as _, Entity, IntoElement, Modifiers, MouseButton, ScrollDelta, ScrollEvent,
    TestAppContext, TouchPhase, VisualTestContext, point, px, size,
};
use zn_ui_list::ItemsPaneView;
use zn_ui_state::{AppState, GroupBy};
use zn_test_fixtures::{EnvIsolationGuard, TempLibraryFixture};
use zn_ui_tests::seed_large_library;

const ITEMS: usize = 1500;
const YEARS: usize = 21;

struct Rig<'a> {
    cx: &'a mut VisualTestContext,
    view: Entity<ItemsPaneView>,
    state: Entity<AppState>,
    _fixture: TempLibraryFixture,
    _env: EnvIsolationGuard,
}

fn rig<'a>(cx: &'a mut TestAppContext) -> Rig<'a> {
    let fixture = seed_large_library(ITEMS).expect("seed temp library");
    let env = EnvIsolationGuard::enter(Some(&fixture));
    let app_state =
        AppState::open(Some(fixture.db_path_str().unwrap().to_owned()), false).expect("open");
    cx.update(|cx| cx.set_global(app_state.build_theme_tokens()));
    let state = cx.update(|cx| cx.new(|_| app_state));
    let st = state.clone();
    let (view, vcx) = cx.add_window_view(move |_, cx| ItemsPaneView::new(st, cx));
    let mut r = Rig { cx: vcx, view, state, _fixture: fixture, _env: env };
    r.wait_for_full_load();
    r.state.update(r.cx, |st, cx| st.set_group_by(GroupBy::Year, cx));
    r.wait_for_full_load();
    r.settle();
    r
}

impl Rig<'_> {
    fn wait_for_full_load(&mut self) {
        let deadline = Instant::now() + Duration::from_secs(30);
        loop {
            self.state.update(self.cx, |st, cx| st.poll_service_events(cx));
            let (loaded, total) = self.cx.read(|cx| {
                let st = self.state.read(cx);
                (st.items.len() as i64, st.total_items)
            });
            if total > 0 && loaded == total {
                return;
            }
            assert!(Instant::now() < deadline, "list never finished loading: {loaded} of {total}");
            std::thread::sleep(Duration::from_millis(25));
        }
    }

    fn redraw(&mut self) {
        let v = self.view.clone();
        self.cx.draw(point(px(0.), px(0.)), size(px(1000.), px(800.)), move |_, _| v.into_element());
    }

    /// Draw twice: the first frame measures the rows, the second places the thumb.
    fn settle(&mut self) {
        self.cx.executor().advance_clock(Duration::from_millis(50));
        self.cx.run_until_parked();
        self.redraw();
        self.redraw();
    }

    fn geometry(&self) -> zn_ui_list::ScrollbarGeometry {
        self.cx
            .read(|cx| self.view.read(cx).scrollbar_geometry())
            .expect("the list is longer than the window, so it has a scrollbar")
    }

    fn fraction(&self) -> f32 {
        self.cx.read(|cx| self.view.read(cx).scroll_fraction()).expect("scroll position")
    }

    fn label(&self) -> Option<(String, Option<String>)> {
        self.cx.read(|cx| self.view.read(cx).scroll_label_text())
    }

    fn top_group(&self) -> Option<String> {
        self.cx.read(|cx| self.view.read(cx).top_visible_group())
    }

    fn last_row_visible(&self) -> bool {
        self.cx.read(|cx| self.view.read(cx).last_card_row_visible())
    }

    fn group_labels(&self) -> Vec<String> {
        self.cx.read(|cx| {
            zn_ui_list::displayed_groups(self.state.read(cx)).into_iter().map(|(l, _)| l).collect()
        })
    }

    fn mouse_move(&mut self, p: gpui::Point<gpui::Pixels>, pressed: bool) {
        self.cx.simulate_mouse_move(
            p,
            pressed.then_some(MouseButton::Left),
            Modifiers::default(),
        );
        self.settle();
    }
}

#[gpui::test]
fn dragging_the_thumb_scrolls_the_list_and_names_the_group(cx: &mut TestAppContext) {
    let mut r = rig(cx);

    // The thumb is sized for the whole list: 1,500 cards in a window a few cards tall.
    let g = r.geometry();
    assert!(g.thumb.size.height < g.track.size.height / 4.0, "thumb {:?} track {:?}", g.thumb, g.track);
    assert!(g.thumb.origin.y <= g.track.origin.y + px(1.0), "starts at the top");
    assert_eq!(r.fraction(), 0.0);
    assert!(r.label().is_none(), "no label while the list is at rest");
    let groups = r.group_labels();
    assert_eq!(groups.len(), YEARS);
    assert!(!r.last_row_visible());

    // Press the thumb (grabbing its middle) and drag to the middle of the track.
    let grab = g.thumb.center();
    let track_top = f32::from(g.track.origin.y);
    let travel = f32::from(g.track.size.height) - f32::from(g.thumb.size.height);
    r.mouse_move(grab, false);
    r.cx.simulate_mouse_down(grab, MouseButton::Left, Modifiers::default());
    r.settle();
    let mid_y = track_top + travel / 2.0 + f32::from(g.thumb.size.height) / 2.0;
    r.mouse_move(point(grab.x, px(mid_y)), true);

    let f = r.fraction();
    assert!((f - 0.5).abs() < 0.03, "thumb dragged to the middle scrolls to the middle, got {f}");
    let mid_top = r.top_group().expect("a group is at the top of the view");
    assert!(groups.contains(&mid_top));
    assert_ne!(mid_top, groups[0], "moved away from the first group");
    assert_ne!(mid_top, *groups.last().unwrap(), "not yet at the last group");
    let (title, detail) = r.label().expect("label shows while dragging");
    assert_eq!(title, mid_top, "the label names the group at the top of the view");
    assert!(detail.as_deref().is_some_and(|d| d.ends_with("items")), "count shown: {detail:?}");
    assert!(!r.last_row_visible());

    // Keep dragging to the very bottom (past the end of the track): the last group is reachable.
    let bottom = f32::from(g.track.origin.y) + f32::from(g.track.size.height) - 2.0;
    r.mouse_move(point(grab.x, px(bottom)), true);
    assert!(r.fraction() > 0.995, "dragged to the bottom, got {}", r.fraction());
    assert!(r.last_row_visible(), "the last row of the last group is on screen");
    let (title, _) = r.label().expect("label still showing");
    assert_eq!(title, *groups.last().unwrap(), "label names the last group");
    assert_eq!(r.top_group().as_deref(), Some(title.as_str()));
    let g_end = r.geometry();
    assert!(
        (g_end.thumb.bottom() - g_end.track.bottom()).abs() < px(2.0),
        "thumb rests on the bottom of the track"
    );

    // Back to the top in one drag.
    r.mouse_move(point(grab.x, px(track_top - 1.0)), true);
    assert!(r.fraction() < 0.005);
    assert_eq!(r.top_group().as_deref(), Some(groups[0].as_str()));

    // Letting go ends the drag: further moves do nothing, and the label goes after a moment.
    r.cx.simulate_mouse_up(point(grab.x, px(track_top)), MouseButton::Left, Modifiers::default());
    r.settle();
    let before = r.fraction();
    r.mouse_move(point(grab.x, px(bottom)), true);
    assert_eq!(r.fraction(), before, "no drag after the button was released");
    r.cx.executor().advance_clock(Duration::from_millis(2000));
    r.settle();
    assert!(r.label().is_none(), "label hides after the list stops moving");
}

#[gpui::test]
fn pressing_the_empty_track_jumps_there_and_the_wheel_moves_the_thumb(cx: &mut TestAppContext) {
    let mut r = rig(cx);
    let g = r.geometry();

    // Press the empty track three quarters of the way down: the thumb centres on the pointer.
    let y = f32::from(g.track.origin.y) + f32::from(g.track.size.height) * 0.75;
    let p = point(g.track.center().x, px(y));
    r.cx.simulate_mouse_down(p, MouseButton::Left, Modifiers::default());
    r.settle();
    let f = r.fraction();
    assert!((f - 0.75).abs() < 0.06, "jumped to about three quarters, got {f}");
    let t = r.geometry().thumb;
    assert!((t.center().y - px(y)).abs() < px(3.0), "thumb centred on the pointer");
    r.cx.simulate_mouse_up(p, MouseButton::Left, Modifiers::default());
    r.settle();

    // The mouse wheel still scrolls the list, and the thumb follows it.
    let before_thumb = r.geometry().thumb.origin.y;
    let before = r.fraction();
    let list_centre = point(px(400.0), px(400.0));
    r.cx.simulate_event(ScrollEvent {
        position: list_centre,
        delta: ScrollDelta::Pixels(point(px(0.), px(-600.))),
        modifiers: Modifiers::default(),
        touch_phase: TouchPhase::Moved,
        ..Default::default()
    });
    r.settle();
    assert!(r.fraction() > before, "wheel scrolled further down");
    assert!(r.geometry().thumb.origin.y > before_thumb, "the thumb moved with the wheel");
    assert!(r.label().is_some(), "label shows briefly while the wheel moves");
    r.cx.executor().advance_clock(Duration::from_millis(2000));
    r.settle();
    assert!(r.label().is_none(), "and goes away once it stops");
}

#[gpui::test]
fn in_the_classic_view_dragging_the_thumb_to_the_bottom_reaches_the_last_row(cx: &mut TestAppContext) {
    // The Classic (table) view's rows are not as tall as the scrollbar's own estimate, so the
    // thumb has to map onto the table's real scroll range or the drag stops short of the end.
    let mut r = rig(cx);
    r.state.update(r.cx, |st, cx| {
        st.view_mode = zn_ui_state::ViewMode::Table;
        cx.notify();
    });
    r.settle();
    let g = r.geometry();
    let grab = g.thumb.center();
    r.mouse_move(grab, false);
    r.cx.simulate_mouse_down(grab, MouseButton::Left, Modifiers::default());
    r.settle();
    let bottom = f32::from(g.track.origin.y) + f32::from(g.track.size.height) - 2.0;
    r.mouse_move(point(grab.x, px(bottom)), true);
    assert!(
        r.cx.read(|cx| r.view.read(cx).table_scrolled_to_end()),
        "dragged to the bottom, the table is at its last row"
    );
    assert!(r.fraction() > 0.995, "thumb at the bottom, got {}", r.fraction());
    r.cx.simulate_mouse_up(point(grab.x, px(bottom)), MouseButton::Left, Modifiers::default());
    r.settle();
}
