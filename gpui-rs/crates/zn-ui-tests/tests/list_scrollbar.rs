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
    rig_of(ITEMS, cx)
}

fn rig_of<'a>(items: usize, cx: &'a mut TestAppContext) -> Rig<'a> {
    let fixture = seed_large_library(items).expect("seed temp library");
    let env = EnvIsolationGuard::enter(Some(&fixture));
    let mut app_state =
        AppState::open(Some(fixture.db_path_str().unwrap().to_owned()), false).expect("open");
    app_state.ask_before_trash = false;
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

/// The keyboard deletes one card after the other, so the next one has to stay under the eyes.
#[gpui::test]
fn the_list_stays_where_it_is_when_a_card_is_deleted(cx: &mut TestAppContext) {
    delete_cards_in_the_middle(&mut rig(cx));
}

#[gpui::test]
fn the_list_stays_where_it_is_when_a_deleted_card_comes_back(cx: &mut TestAppContext) {
    let mut r = rig_of(400, cx);
    let (row, place, group) = delete_cards_in_the_middle(&mut r);
    assert!(r.state.update(r.cx, |st, cx| st.undo(cx)));
    r.wait_for_full_load();
    r.settle();
    assert_eq!((card(&mut r, row), r.top_group()), (Some(place), group));

    // Another list starts at the top.
    r.state.update(r.cx, |st, cx| st.set_view(zn_ui_state::LibraryView::Collection("LCOL0001".into()), cx));
    r.wait_for_full_load();
    r.settle();
    r.state.update(r.cx, |st, cx| st.set_view(zn_ui_state::LibraryView::MyLibrary, cx));
    r.wait_for_full_load();
    r.settle();
    assert_eq!(r.fraction(), 0.0);
}

fn card(r: &mut Rig, row: usize) -> Option<gpui::Bounds<gpui::Pixels>> {
    r.cx.debug_bounds(Box::leak(format!("card-surface-{row}").into_boxed_str()))
}

/// Scrolls to the middle, deletes three cards there, and returns the row, its place and the group at the top.
fn delete_cards_in_the_middle(r: &mut Rig) -> (usize, gpui::Bounds<gpui::Pixels>, Option<String>) {
    let g = r.geometry();
    let grab = g.thumb.center();
    r.mouse_move(grab, false);
    r.cx.simulate_mouse_down(grab, MouseButton::Left, Modifiers::default());
    r.settle();
    r.mouse_move(point(grab.x, g.track.center().y), true);
    r.cx.simulate_mouse_up(point(grab.x, g.track.center().y), MouseButton::Left, Modifiers::default());
    r.settle();

    let row = (0..ITEMS + YEARS)
        .find(|row| card(r, *row).is_some_and(|b| b.top() > px(300.)) && card(r, row + 1).is_some())
        .expect("two cards on screen");
    let (place, below) = (card(r, row).unwrap(), card(r, row + 1).unwrap());
    let group = r.top_group();
    assert!(r.fraction() > 0.3);
    let selected = |r: &Rig| r.cx.read(|cx| r.state.read(cx).primary_selected.clone()).expect("selected");
    r.cx.simulate_click(place.center(), Modifiers::default());
    r.settle();
    let mut gone = vec![selected(r)];

    for _ in 0..3 {
        r.cx.simulate_keystrokes("delete");
        r.wait_for_full_load();
        r.settle();
        assert!(!gone.contains(&selected(r)), "the next one is selected");
        assert_eq!(card(r, row), Some(place), "the next card takes the place of the deleted one");
        assert_eq!(card(r, row + 1), Some(below));
        assert_eq!(r.top_group(), group);
        gone.push(selected(r));
    }
    (row, place, group)
}

type Act = Box<dyn Fn(&mut Rig, &str)>;

/// Actions with the keyboard and from menus, on the selected paper.
fn actions() -> Vec<(&'static str, Act)> {
    use zn_ui_state::{CardDensity, ChildOrder, MenuAction, ViewMode};
    let keys = |k: &'static str| -> Act { Box::new(move |r, _| r.cx.simulate_keystrokes(k)) };
    let menu = |f: fn(&str) -> MenuAction| -> Act {
        Box::new(move |r, key| {
            let action = f(key);
            r.state.update(r.cx, |st, cx| st.run_menu_action(action, cx));
        })
    };
    let act = |f: fn(&mut AppState, &str, &mut gpui::Context<AppState>)| -> Act {
        Box::new(move |r, key| r.state.update(r.cx, |st, cx| f(st, key, cx)))
    };
    vec![
        ("space", keys("space")),
        ("m", keys("m")),
        ("1 (colour tag)", keys("1")),
        ("1 again", keys("1")),
        ("right (open)", keys("right")),
        ("left (close)", keys("left")),
        ("ctrl-a", keys("ctrl-a")),
        ("escape", keys("escape")),
        ("escape again", keys("escape")),
        ("plus (open all)", keys("+")),
        ("minus (close all)", keys("-")),
        ("ctrl-shift-a", keys("ctrl-shift-a")),
        ("ctrl-shift-c", keys("ctrl-shift-c")),
        ("menu key", keys("shift-f10")),
        ("escape menu", act(|st, _, cx| { st.open_menu = None; cx.notify(); })),
        ("star", menu(|k| MenuAction::ToggleStar(k.into()))),
        ("unstar", menu(|k| MenuAction::ToggleStar(k.into()))),
        ("delete", keys("delete")),
        ("undo delete", act(|st, _, cx| { st.undo(cx); })),
        ("redo delete", act(|st, _, cx| { st.redo(cx); })),
        ("undo delete 2", act(|st, _, cx| { st.undo(cx); })),
        ("add note", act(|st, k, cx| st.create_child_note(k, cx))),
        ("add tag", act(|st, k, cx| st.add_tag_to_item(k, "fresh", cx))),
        ("undo tag", act(|st, _, cx| { st.undo(cx); })),
        ("edit title", act(|st, k, cx| { st.patch_item_field(k, "title", "AAA other".into(), cx); })),
        ("edit year", act(|st, k, cx| { st.patch_item_field(k, "date", "2001".into(), cx); })),
        ("add to collection", act(|st, k, cx| { st.add_item_to_collection(k, "LCOL0006", cx); })),
        ("tag colour", act(|st, _, cx| st.set_tag_color("Review", Some("#ff0000"), cx))),
        ("reload", act(|st, _, cx| st.reload_all_async(cx))),
        ("new paper from sync", act(|st, _, cx| {
            st.db().execute("INSERT INTO items(key,item_type,title,year,data,date_added,date_modified) SELECT 'SYNCNEW1',item_type,'AAAA',2100,data,date_added,date_modified FROM items LIMIT 1", &[]).unwrap();
            st.reload_all_async(cx);
        })),
        ("paper gone by sync", act(|st, _, cx| {
            st.db().execute("DELETE FROM items WHERE key='SYNCNEW1'", &[]).unwrap();
            st.reload_all_async(cx);
        })),
        ("checkboxes off", menu(|_| MenuAction::ToggleListCheckboxes)),
        ("checkboxes on", menu(|_| MenuAction::ToggleListCheckboxes)),
        ("child order", menu(|_| MenuAction::SetChildOrder(ChildOrder::ByTitle))),
        ("compact", menu(|_| MenuAction::SetCardDensity(CardDensity::Compact))),
        ("comfortable", menu(|_| MenuAction::SetCardDensity(CardDensity::Comfortable))),
        ("card field", menu(|_| MenuAction::ToggleCardField("volume".into()))),
        ("card field off", menu(|_| MenuAction::ToggleCardField("volume".into()))),
        ("item pane off", menu(|_| MenuAction::ToggleRightPane)),
        ("sidebar off", menu(|_| MenuAction::ToggleLeftSidebar)),
        ("other view and back", act(|st, _, cx| {
            let (now, other) = if st.view_mode == ViewMode::Cards { (ViewMode::Cards, ViewMode::Table) } else { (ViewMode::Table, ViewMode::Cards) };
            st.set_view_mode(other, cx);
            st.set_view_mode(now, cx);
        })),
    ]
}

/// Zinc reads only what changed. After each action, the list is what reading all of it again gives.
#[gpui::test]
fn after_each_action_the_list_is_what_the_library_says(cx: &mut TestAppContext) {
    use zn_ui_state::{CardOption, MenuAction, SortDir, SortLevel};
    let act = |f: fn(&mut AppState, &str, &mut gpui::Context<AppState>)| -> Act {
        Box::new(move |r, key| r.state.update(r.cx, |st, cx| f(st, key, cx)))
    };
    let mut all = actions();
    all.extend([
        ("duplicate", act(|st, k, cx| st.duplicate_items(vec![k.to_owned()], cx))),
        ("delete two", act(|st, k, cx| {
            let other = st.items[0].key.clone();
            st.set_items_deleted(&[k.to_owned(), other], true, cx);
        })),
        ("undo both", act(|st, _, cx| { st.undo(cx); })),
        ("note for delete", act(|st, k, cx| st.create_child_note(k, cx))),
        ("delete the note", act(|st, k, cx| {
            let note = st.db().query_rows("SELECT key FROM items WHERE parent_key = ? AND item_type = 'note'", &[zn_base::traits::SqlValue::Text(k.to_owned())]).unwrap();
            let note = note[0].get_str("key").unwrap().to_owned();
            st.set_items_deleted(&[note], true, cx);
        })),
        ("undo the note", act(|st, _, cx| { st.undo(cx); })),
        ("remove a tag", act(|st, k, cx| {
            st.add_tag_to_item(k, "fresh", cx);
            st.remove_tag_from_item(k, "fresh", cx);
        })),
        ("rename a tag", act(|st, _, cx| st.rename_tag("GPU", "Graphics", cx))),
        ("two at once", act(|st, k, cx| {
            st.add_tag_to_item(k, "one", cx);
            st.create_child_note(k, cx);
            st.reload_all_async(cx);
            st.patch_item_field(k, "title", "Zebra".into(), cx);
        })),
        ("sort by title", act(|st, _, cx| st.set_sort_levels(vec![SortLevel { key: "title".into(), dir: SortDir::Asc }], cx))),
        ("search", act(|st, _, cx| st.set_filter_query("calibration".into(), cx))),
        ("edit in a search", act(|st, k, cx| st.patch_item_field(k, "title", "no longer found".into(), cx))),
        ("search cleared", act(|st, _, cx| st.set_filter_query(String::new(), cx))),
        ("star in the list", act(|st, k, cx| st.run_menu_action(MenuAction::ToggleStar(k.into()), cx))),
    ]);
    for (group, tags_open) in [(GroupBy::Year, true), (GroupBy::None, false)] {
        let mut r = app_rig(120, cx);
        r.state.update(r.cx, |st, cx| {
            st.tags_section_open = tags_open;
            st.set_group_by(group, cx);
        });
        calm(&mut r);
        for (name, run) in &all {
            let key = select_in_the_middle(&mut r);
            run(&mut r, &key);
            calm(&mut r);
            // Citation keys are made in the background. They are only in the list when it shows them.
            let list = |r: &Rig| r.cx.read(|cx| {
                let st = r.state.read(cx);
                let mut items = st.items.clone();
                items.iter_mut().filter_map(|item| item.fields.as_mut()).for_each(|fields| drop(fields.remove("citationKey")));
                (items, zn_ui_list::displayed_groups(st))
            });
            let shown = list(&r);
            r.state.update(r.cx, |st, cx| st.reload_all_async(cx));
            calm(&mut r);
            let fresh = list(&r);
            let differs = shown.0.iter().zip(&fresh.0).find(|(a, b)| a != b);
            assert!(shown.0 == fresh.0, "{name}: {} and {} items\n{differs:?}", shown.0.len(), fresh.0.len());
            assert_eq!(shown.1, fresh.1, "{name}");
        }
        r.state.update(r.cx, |st, cx| st.run_menu_action(MenuAction::ToggleCardOption(CardOption::Citekey), cx));
        calm(&mut r);
        r.cx.read(|cx| {
            let without = r.state.read(cx).items.iter().filter(|item| {
                !item.fields.as_ref().is_some_and(|fields| fields["citationKey"].is_string())
            });
            assert_eq!(without.count(), 0, "citation keys that are missing");
        });
    }
}

/// Each action leaves the paper at the top where it is, in both views.
#[gpui::test]
fn no_action_moves_the_list(cx: &mut TestAppContext) {
    use zn_ui_state::{SortDir, SortLevel, ViewMode};
    let actions = actions();
    // Far enough down that the first page alone does not reach the middle.
    let mut r = app_rig(2400, cx);
    let mut moved = Vec::new();
    for mode in [ViewMode::Cards, ViewMode::Table] {
        r.state.update(r.cx, |st, cx| {
            st.set_view_mode(mode, cx);
            st.set_sort_levels(vec![SortLevel { key: "year".into(), dir: SortDir::Desc }], cx);
            st.set_group_by(GroupBy::Year, cx);
        });
        calm(&mut r);
        for (name, run) in &actions {
            let key = select_in_the_middle(&mut r);
            let before = first_paper(&r);
            assert!(before.is_some());
            run(&mut r, &key);
            r.settle();
            let at_once = first_paper(&r);
            calm(&mut r);
            if at_once != before || first_paper(&r) != before {
                moved.push(format!("{mode:?}, {name}: {before:?}, then {at_once:?}, then {:?}", first_paper(&r)));
            }
        }
    }
    assert!(moved.is_empty(), "{moved:#?}");
}

/// The window waits for these loads: they read what is on screen and some more, never the whole library.
#[gpui::test]
fn a_change_does_not_wait_for_the_whole_list(cx: &mut TestAppContext) {
    let mut r = app_rig(5000, cx);
    let mut loaded_at_once = |r: &mut Rig| {
        let loaded = r.state.update(r.cx, |st, _| {
            st.reload_items_sync();
            st.items.len()
        });
        calm(r);
        assert_eq!(r.cx.read(|cx| r.state.read(cx).items.len()), 5000, "the rest follows");
        loaded
    };
    assert_eq!(loaded_at_once(&mut r), 500);
    select_in_the_middle(&mut r);
    let loaded = loaded_at_once(&mut r);
    assert!((2500..=4000).contains(&loaded), "{loaded}");
    r.state.update(r.cx, |st, cx| st.set_view(zn_ui_state::LibraryView::Unfiled, cx));
    calm(&mut r);
    r.state.update(r.cx, |st, cx| st.set_view(zn_ui_state::LibraryView::MyLibrary, cx));
    calm(&mut r);
    assert_eq!(loaded_at_once(&mut r), 500, "another view starts at the top");
}

/// The copy is the newest paper, so here it comes last, long after the first page.
#[gpui::test]
fn a_copy_far_down_is_selected_and_in_sight(cx: &mut TestAppContext) {
    use zn_ui_state::{SortDir, SortLevel};
    let mut r = app_rig(2000, cx);
    r.state.update(r.cx, |st, cx| {
        st.set_group_by(GroupBy::None, cx);
        st.set_sort_levels(vec![SortLevel { key: "dateAdded".into(), dir: SortDir::Asc }], cx);
    });
    calm(&mut r);
    let original = r.cx.read(|cx| r.state.read(cx).items[0].key.clone());
    r.state.update(r.cx, |st, cx| st.duplicate_items(vec![original.clone()], cx));
    calm(&mut r);
    calm(&mut r);
    let copy = r.cx.read(|cx| r.state.read(cx).primary_selected.clone()).expect("selected");
    assert_ne!(copy, original);
    assert_eq!(r.cx.read(|cx| r.state.read(cx).items.last().unwrap().key.clone()), copy);
    assert!(in_sight(&r, &copy));
}

/// The values that a plugin sorts by can arrive a while after the click, and move every row again.
#[gpui::test]
fn the_selected_paper_stays_in_sight_when_the_order_settles_later(cx: &mut TestAppContext) {
    use zn_ui_state::{SortDir, SortLevel, ViewMode};
    let mut r = app_rig(1_000, cx);
    for mode in [ViewMode::Cards, ViewMode::Table] {
        r.state.update(r.cx, |st, cx| st.set_view_mode(mode, cx));
        let selected = select_in_the_middle(&mut r);
        let dir = if mode == ViewMode::Cards { SortDir::Asc } else { SortDir::Desc };
        r.state.update(r.cx, |st, cx| st.set_sort_levels(vec![SortLevel { key: "title".into(), dir }], cx));
        calm(&mut r);
        let settle = |r: &mut Rig, last_digits_first: bool| {
            r.state.update(r.cx, |st, cx| {
                st.items.sort_by_key(|item| {
                    let number = item.key.chars();
                    if last_digits_first { number.rev().collect::<String>() } else { number.collect() }
                });
                st.bump_items_revision();
                cx.notify();
            });
            calm(r);
        };
        settle(&mut r, true);
        assert!(in_sight(&r, &selected), "{mode:?}: after sorting");
        // Whoever has selected another paper since keeps the place.
        let first = first_paper(&r).expect("a paper").0;
        r.state.update(r.cx, |st, cx| {
            let at = st.items.iter().position(|item| item.key == first).unwrap();
            st.select_item(st.items[at + 3].key.clone(), at + 3, false, false, cx);
        });
        calm(&mut r);
        settle(&mut r, false);
        assert!(in_sight(&r, &first), "{mode:?}: after a click");
    }
}

/// The papers on screen, whichever kind of search is on.
fn shown(r: &Rig) -> Vec<String> {
    r.cx.read(|cx| {
        let st = r.state.read(cx);
        if st.fulltext_results_shown() {
            st.fulltext_hits.iter().map(|hit| hit.key.clone()).collect()
        } else if st.is_semantic_results_mode() {
            st.hybrid_search_hits.iter().map(|hit| hit.key.clone()).collect()
        } else {
            st.items.iter().map(|item| item.key.clone()).collect()
        }
    })
}

/// Keys act on the results, in their order.
#[gpui::test]
fn the_keyboard_works_in_the_results_of_each_search(cx: &mut TestAppContext) {
    use zn_ui_state::QuickSearchMode;
    let mut r = app_rig(300, cx);
    for mode in [QuickSearchMode::Everything, QuickSearchMode::Fulltext, QuickSearchMode::Semantic] {
        r.state.update(r.cx, |st, cx| {
            st.set_group_by(if mode == QuickSearchMode::Everything { GroupBy::None } else { GroupBy::Year }, cx);
            st.set_qmode(mode, cx);
            st.set_filter_query("calibration".into(), cx);
        });
        calm(&mut r);
        let results = shown(&r);
        assert!((10..200).contains(&results.len()), "{mode:?}: {}", results.len());
        r.state.update(r.cx, |st, cx| st.select_item(results[1].clone(), 1, false, false, cx));
        let list = r.cx.read(|cx| gpui::Focusable::focus_handle(r.view.read(cx), cx));
        r.cx.update(|window, cx| list.focus(window, cx));
        let primary = |r: &Rig| r.cx.read(|cx| r.state.read(cx).primary_selected.clone());
        r.cx.simulate_keystrokes("down");
        assert_eq!(primary(&r).as_ref(), Some(&results[2]), "{mode:?}: down");
        r.cx.simulate_keystrokes("end");
        assert_eq!(primary(&r).as_ref(), results.last(), "{mode:?}: end");
        if mode != QuickSearchMode::Everything {
            calm(&mut r);
            let last: &'static str = format!("result-{}", results.len() - 1).leak();
            let bounds = r.cx.debug_bounds(last).expect("the last result is drawn");
            let window = r.cx.update(|window, _| window.viewport_size());
            assert!(bounds.bottom() <= window.height && bounds.top() > px(0.), "{mode:?}: {bounds:?}");
        }
        r.cx.simulate_keystrokes("home shift-down");
        assert_eq!(r.cx.read(|cx| r.state.read(cx).selected_keys.clone()), results[..2], "{mode:?}: shift and down");
        r.cx.simulate_keystrokes("ctrl-a");
        assert_eq!(r.cx.read(|cx| r.state.read(cx).selected_keys.clone()), results, "{mode:?}: select all");
        // Afterwards the whole list is back.
        r.state.update(r.cx, |st, cx| st.set_filter_query(String::new(), cx));
        calm(&mut r);
        assert_eq!(shown(&r).len(), 300, "{mode:?}: without the search");
    }
}

/// Each kind of search looks only where one is: in this collection, with this tag, or in the Trash.
#[gpui::test]
fn each_search_looks_only_where_one_is(cx: &mut TestAppContext) {
    use zn_ui_state::{LibraryView, QuickSearchMode};
    let mut r = app_rig(600, cx);
    let trashed: Vec<String> = r.cx.read(|cx| r.state.read(cx).items.iter().step_by(3).map(|item| item.key.clone()).collect());
    r.state.update(r.cx, |st, cx| st.set_items_deleted(&trashed, true, cx));
    calm(&mut r);
    let tag = r.cx.read(|cx| {
        let items = &r.state.read(cx).items;
        let found = items.iter().find(|item| item.title.to_lowercase().contains("calibration")).expect("a paper");
        found.tags.as_ref().expect("tags")[0].tag.clone()
    });
    for mode in QuickSearchMode::ALL {
        for (view, tag) in [(LibraryView::Collection("LCOL0001".into()), None), (LibraryView::MyLibrary, Some(tag.as_str())), (LibraryView::Trash, None), (LibraryView::MyLibrary, None)] {
            r.state.update(r.cx, |st, cx| {
                st.set_filter_query(String::new(), cx);
                st.clear_tag_filter(cx);
                st.set_view(view.clone(), cx);
                if let Some(tag) = tag {
                    st.toggle_tag_filter(tag, cx);
                }
            });
            calm(&mut r);
            let here: std::collections::HashSet<String> = shown(&r).into_iter().collect();
            r.state.update(r.cx, |st, cx| {
                st.set_qmode(*mode, cx);
                st.set_filter_query("calibration".into(), cx);
            });
            calm(&mut r);
            let results = shown(&r);
            assert!(!results.is_empty(), "{mode:?} {view:?} {tag:?}");
            assert!(results.iter().all(|key| here.contains(key)), "{mode:?} {view:?} {tag:?}");
        }
    }
}

/// A search keeps the papers it hides in memory. What changes meanwhile is right when they are back.
#[gpui::test]
fn what_changes_behind_a_search_is_shown_after_it(cx: &mut TestAppContext) {
    use zn_ui_state::QuickSearchMode;
    let mut r = app_rig(300, cx);
    for mode in QuickSearchMode::ALL {
        r.state.update(r.cx, |st, cx| {
            st.set_qmode(*mode, cx);
            st.set_filter_query("calibration".into(), cx);
        });
        calm(&mut r);
        let results: std::collections::HashSet<String> = shown(&r).into_iter().collect();
        let all = r.cx.read(|cx| {
            let rows = r.state.read(cx).db().query_rows("SELECT key FROM items WHERE parent_key IS NULL AND deleted = 0 ORDER BY key", &[]).unwrap();
            rows.iter().map(|row| row.get_str("key").unwrap().to_owned()).collect::<Vec<_>>()
        });
        let mut hidden = all.iter().filter(|key| !results.contains(*key)).cloned();
        let (edited, noted, deleted) = (hidden.next().unwrap(), hidden.next().unwrap(), hidden.next().unwrap());
        let title = format!("New title {mode:?}");
        r.state.update(r.cx, |st, cx| st.patch_item_field(&edited, "title", serde_json::Value::String(title.clone()), cx));
        calm(&mut r);
        let notes = |r: &Rig| r.cx.read(|cx| r.state.read(cx).items.iter().find(|item| item.key == noted).map(|item| item.note_count));
        r.state.update(r.cx, |st, cx| st.create_child_note(&noted, cx));
        calm(&mut r);
        // Another search in between.
        r.state.update(r.cx, |st, cx| st.set_filter_query("learning".into(), cx));
        calm(&mut r);
        r.state.update(r.cx, |st, cx| st.set_items_deleted(std::slice::from_ref(&deleted), true, cx));
        calm(&mut r);
        r.state.update(r.cx, |st, cx| st.set_filter_query(String::new(), cx));
        calm(&mut r);
        let mut now = shown(&r);
        now.sort();
        assert_eq!(now, all.into_iter().filter(|key| *key != deleted).collect::<Vec<_>>(), "{mode:?}");
        let shown_title = r.cx.read(|cx| r.state.read(cx).items.iter().find(|item| item.key == edited).unwrap().title.clone());
        assert_eq!(shown_title, title, "{mode:?}");
        assert!(notes(&r) >= Some(1), "{mode:?}: {:?}", notes(&r));
    }
}

/// Some features reload the list without the means to start a search. The next poll starts it.
#[gpui::test]
fn a_semantic_search_survives_every_reload(cx: &mut TestAppContext) {
    use zn_base::traits::SqlBackend as _;
    use zn_ui_state::QuickSearchMode;
    let mut r = app_rig(120, cx);
    r.state.update(r.cx, |st, cx| {
        st.set_qmode(QuickSearchMode::Semantic, cx);
        st.set_filter_query("calibration".into(), cx);
    });
    calm(&mut r);
    let results = shown(&r);
    assert!((1..120).contains(&results.len()));

    // A found paper gets another title.
    let db = r._fixture.open_db().unwrap();
    let sql = "UPDATE items SET title = 'Calibration, renamed', data = json_set(data, '$.title', 'Calibration, renamed') WHERE key = ?";
    db.execute(sql, &[zn_base::traits::SqlValue::Text(results[0].clone())]).unwrap();
    r.state.update(r.cx, |st, cx| {
        st.reload_all_sync();
        cx.notify();
    });
    calm(&mut r);
    let titles = |r: &Rig| r.cx.read(|cx| {
        let st = r.state.read(cx);
        (st.hybrid_search_hits.iter().any(|hit| hit.title == "Calibration, renamed"), st.items.iter().any(|item| item.title == "Calibration, renamed"))
    });
    assert_eq!(titles(&r), (true, true));

    // A new item comes before the typed search has started.
    for query in ["calibratio", "calibration"] {
        r.state.update(r.cx, |st, cx| {
            st.type_filter_query(query.into(), cx);
            st.create_new_item("book", "Unrelated", cx);
        });
        calm(&mut r);
        assert!(!r.cx.read(|cx| r.state.read(cx).search_pending), "{query}");
        assert!(shown(&r).len() < 120, "{query}");
    }

    // Semantic search is switched off while it is running.
    r.state.update(r.cx, |st, cx| {
        st.set_filter_query("calibration".into(), cx);
        st.set_semantic_enabled(false, cx);
    });
    calm(&mut r);
    assert!(!r.cx.read(|cx| r.state.read(cx).search_pending));
    let left = r.cx.read(|cx| r.state.read(cx).items.len());
    assert!((1..120).contains(&left), "{left}");
}

/// The results can be sorted like the list. The best match is first again when one asks for it.
#[gpui::test]
fn the_results_of_a_search_can_be_sorted(cx: &mut TestAppContext) {
    use zn_ui_state::{MenuAction, QuickSearchMode, SortDir, SortLevel};
    let mut r = app_rig(300, cx);
    for mode in [QuickSearchMode::Fulltext, QuickSearchMode::Semantic] {
        r.state.update(r.cx, |st, cx| {
            st.set_qmode(mode, cx);
            st.set_filter_query("calibration".into(), cx);
        });
        calm(&mut r);
        let best = shown(&r);
        for (key, dir) in [("year", SortDir::Desc), ("title", SortDir::Asc), ("creator", SortDir::Desc)] {
            let level = SortLevel { key: key.into(), dir };
            r.state.update(r.cx, |st, cx| {
                st.run_menu_action(MenuAction::SortResults(Some(level.clone())), cx);
            });
            calm(&mut r);
            let results = shown(&r);
            let (rows, in_list) = r.cx.read(|cx| {
                let st = r.state.read(cx);
                let opts = zn_db::db::items::ListOptions {
                    library: Some(1),
                    sort: Some(key.into()),
                    dir: Some(dir.as_str().into()),
                    then: Some("title:asc".into()),
                    ..Default::default()
                };
                let all = zn_db::db::items::list_item_keys(st.db(), &opts).unwrap();
                (st.items.iter().map(|item| item.key.clone()).collect::<Vec<_>>(), all)
            });
            let wanted: Vec<String> = in_list.into_iter().filter(|key| best.contains(key)).collect();
            assert_eq!(results, wanted, "{mode:?} by {key}");
            assert_eq!(rows, results, "{mode:?} by {key}: the keyboard");
        }
        r.state.update(r.cx, |st, cx| st.run_menu_action(MenuAction::SortResults(None), cx));
        calm(&mut r);
        assert_eq!(shown(&r), best, "{mode:?}");
    }
}

#[gpui::test]
fn enter_opens_a_result_at_the_page_of_the_match(cx: &mut TestAppContext) {
    use zn_ui_state::QuickSearchMode;
    let mut r = app_rig(100, cx);
    for mode in [QuickSearchMode::Fulltext, QuickSearchMode::Semantic] {
        r.state.update(r.cx, |st, cx| {
            st.set_qmode(mode, cx);
            st.set_filter_query("calibration".into(), cx);
        });
        calm(&mut r);
        let key = shown(&r)[1].clone();
        r.state.update(r.cx, |st, cx| {
            if mode == QuickSearchMode::Fulltext {
                st.fulltext_hits[1].matched_page = Some(5);
            } else {
                st.hybrid_search_hits[1].matched_page = Some(5);
            }
            st.select_item(key.clone(), 1, false, false, cx);
        });
        let list = r.cx.read(|cx| gpui::Focusable::focus_handle(r.view.read(cx), cx));
        r.cx.update(|window, cx| list.focus(window, cx));
        r.cx.simulate_keystrokes("enter");
        let jump = r.state.update(r.cx, |st, _| st.pending_reader_jump.take());
        assert_eq!(jump, Some((key, 4, Some("calibration".into()))), "{mode:?}");
    }
}

/// The app draws the list again only when the list says so.
#[gpui::test]
fn the_list_is_drawn_again_when_its_options_open(cx: &mut TestAppContext) {
    let mut r = app_rig(20, cx);
    calm(&mut r);
    let drawn = std::rc::Rc::new(std::cell::Cell::new(0));
    let count = drawn.clone();
    let _watch = r.cx.update(|_, cx| cx.observe(&r.view, move |_, _| count.set(count.get() + 1)));
    for change in [|st: &mut AppState| st.customise_open = true, |st: &mut AppState| st.customise_more = true, |st: &mut AppState| st.customise_open = false] {
        drawn.set(0);
        r.state.update(r.cx, |st, cx| {
            change(st);
            cx.notify();
        });
        r.cx.run_until_parked();
        assert!(drawn.get() > 0);
    }
}

/// Only what is in the Trash can be erased.
#[gpui::test]
fn a_paper_that_is_not_in_the_trash_is_never_erased(cx: &mut TestAppContext) {
    use zn_ui_state::MenuAction;
    let mut r = app_rig(60, cx);
    let deleted = |r: &Rig, key: &str| -> Option<i64> {
        r.cx.read(|cx| {
            let sql = "SELECT deleted FROM items WHERE key = ?";
            let rows = r.state.read(cx).db().query_rows(sql, &[zn_base::traits::SqlValue::Text(key.to_owned())]).unwrap();
            rows.first().and_then(|row| row.get_i64("deleted"))
        })
    };
    r.state.update(r.cx, |st, cx| {
        st.delete_permanently(&["STR00050".into()], cx);
        st.run_menu_action(MenuAction::ConfirmDeletePermanently(vec!["STR00051".into()]), cx);
    });
    calm(&mut r);
    assert_eq!((deleted(&r, "STR00050"), deleted(&r, "STR00051")), (Some(0), Some(1)));
}

/// A refresh reads the library on another thread. A change that is made meanwhile, at whatever moment, is not undone
/// on screen by what was read before it.
#[gpui::test]
fn what_was_read_before_a_change_never_replaces_it(cx: &mut TestAppContext) {
    use zn_ui_state::{SortDir, SortLevel};
    let mut r = app_rig(700, cx);
    r.state.update(r.cx, |st, cx| {
        st.db().execute("DELETE FROM item_tags", &[]).unwrap();
        st.set_group_by(GroupBy::None, cx);
        st.reload_all_async(cx);
    });
    calm(&mut r);
    r.state.update(r.cx, |st, cx| st.set_sort_levels(vec![SortLevel { key: "title".into(), dir: SortDir::Asc }], cx));
    calm(&mut r);
    for steps in 0..14 {
        let (gone, edited) = r.cx.read(|cx| {
            let items = &r.state.read(cx).items;
            (items[3].key.clone(), items[6].key.clone())
        });
        r.state.update(r.cx, |st, cx| st.reload_all_async(cx));
        for _ in 0..steps {
            r.cx.executor().tick();
        }
        r.state.update(r.cx, |st, cx| st.set_items_deleted(std::slice::from_ref(&gone), true, cx));
        calm(&mut r);
        assert!(!r.cx.read(|cx| r.state.read(cx).items.iter().any(|item| item.key == gone)), "{steps}: the paper is back");

        // The first edit sorts the list again, the second one comes while that runs.
        r.state.update(r.cx, |st, cx| st.patch_item_field(&edited, "title", format!("Edited {steps}").into(), cx));
        for _ in 0..steps {
            r.cx.executor().tick();
        }
        let doi = format!("10.1/{steps}");
        r.state.update(r.cx, |st, cx| st.patch_item_field(&edited, "DOI", doi.clone().into(), cx));
        calm(&mut r);
        r.cx.read(|cx| {
            let item = r.state.read(cx).items.iter().find(|item| item.key == edited).unwrap();
            assert_eq!(item.fields.as_ref().unwrap()["DOI"], doi.as_str(), "{steps}");
        });
    }
}

/// A search also finds the words of notes. When they go, so does the paper.
#[gpui::test]
fn an_edited_note_leaves_the_results_of_a_search(cx: &mut TestAppContext) {
    use zn_ui_state::QuickSearchMode;
    let mut r = app_rig(120, cx);
    let paper = r.cx.read(|cx| r.state.read(cx).items[5].key.clone());
    let note = r.state.update(r.cx, |st, cx| {
        st.create_child_note(&paper, cx);
        st.editing_note_key.clone().expect("the new note")
    });
    for mode in [QuickSearchMode::Everything, QuickSearchMode::Fulltext] {
        let found = |r: &Rig| {
            r.cx.read(|cx| {
                let st = r.state.read(cx);
                if st.fulltext_results_shown() { st.fulltext_hits.len() } else { st.items.len() }
            })
        };
        r.state.update(r.cx, |st, cx| {
            st.save_note_html(&note, "<p>quokka</p>".into(), cx).unwrap();
            st.set_qmode(mode, cx);
            st.set_filter_query("quokka".into(), cx);
        });
        calm(&mut r);
        assert_eq!(found(&r), 1, "{mode:?}");
        r.state.update(r.cx, |st, cx| st.save_note_html(&note, "<p>wombat</p>".into(), cx).unwrap());
        calm(&mut r);
        assert_eq!(found(&r), 0, "{mode:?}: the word is gone");
    }
}

/// The number of notes is an order as well.
#[gpui::test]
fn deleting_a_note_sorts_by_the_number_of_notes_again(cx: &mut TestAppContext) {
    use zn_ui_state::{SortDir, SortLevel};
    let mut r = app_rig(60, cx);
    let papers = r.cx.read(|cx| [0, 1].map(|at| r.state.read(cx).items[at].key.clone()));
    let note = r.state.update(r.cx, |st, cx| {
        st.set_group_by(GroupBy::None, cx);
        st.set_sort_levels(vec![SortLevel { key: "noteCount".into(), dir: SortDir::Desc }, SortLevel { key: "title".into(), dir: SortDir::Asc }], cx);
        st.create_child_note(&papers[1], cx);
        st.create_child_note(&papers[1], cx);
        st.create_child_note(&papers[0], cx);
        st.create_child_note(&papers[0], cx);
        st.create_child_note(&papers[0], cx);
        st.editing_note_key.clone().unwrap()
    });
    calm(&mut r);
    let first = |r: &Rig| r.cx.read(|cx| r.state.read(cx).items[0].key.clone());
    assert_eq!(first(&r), papers[0]);
    for _ in 0..2 {
        let note = if r.cx.read(|cx| r.state.read(cx).items[0].note_count) == 3 { note.clone() } else {
            r.cx.read(|cx| {
                let sql = "SELECT key FROM items WHERE parent_key = ? AND item_type = 'note' AND deleted = 0";
                let rows = r.state.read(cx).db().query_rows(sql, &[zn_base::traits::SqlValue::Text(papers[0].clone())]).unwrap();
                rows[0].get_str("key").unwrap().to_owned()
            })
        };
        r.state.update(r.cx, |st, cx| st.set_items_deleted(&[note], true, cx));
        calm(&mut r);
    }
    assert_eq!(first(&r), papers[1], "it has two notes, the other one");
}

/// A paper in the Trash or in another library is not among the results, although the index still knows it.
#[gpui::test]
fn semantic_results_are_only_papers_of_this_library(cx: &mut TestAppContext) {
    use zn_ui_state::QuickSearchMode;
    let mut r = app_rig(120, cx);
    r.state.update(r.cx, |st, cx| {
        st.set_qmode(QuickSearchMode::Semantic, cx);
        st.set_filter_query("calibration".into(), cx);
    });
    calm(&mut r);
    let gone = r.cx.read(|cx| r.state.read(cx).hybrid_search_hits[1].key.clone());
    r.state.update(r.cx, |st, cx| {
        st.set_items_deleted(std::slice::from_ref(&gone), true, cx);
        st.set_filter_query("calibration model".into(), cx);
    });
    calm(&mut r);
    r.cx.read(|cx| {
        let hits = &r.state.read(cx).hybrid_search_hits;
        assert!(!hits.is_empty() && !hits.iter().any(|hit| hit.key == gone));
    });
}

/// Without a text, the semantic search is off: another order or collection shows as usual.
#[gpui::test]
fn the_list_works_while_semantic_search_waits_for_a_text(cx: &mut TestAppContext) {
    use zn_ui_state::{LibraryView, QuickSearchMode, SortDir, SortLevel};
    let mut r = app_rig(120, cx);
    r.state.update(r.cx, |st, cx| st.set_qmode(QuickSearchMode::Semantic, cx));
    calm(&mut r);
    r.state.update(r.cx, |st, cx| {
        st.set_group_by(GroupBy::None, cx);
        st.set_sort_levels(vec![SortLevel { key: "title".into(), dir: SortDir::Desc }], cx);
    });
    calm(&mut r);
    r.cx.read(|cx| assert!(r.state.read(cx).items.is_sorted_by(|a, b| a.title.to_lowercase() >= b.title.to_lowercase())));
    r.state.update(r.cx, |st, cx| st.set_view(LibraryView::Collection("LCOL0001".into()), cx));
    calm(&mut r);
    r.cx.read(|cx| assert!((1..119).contains(&r.state.read(cx).items.len())));
}

/// Whatever kind of search is on, its results lose a deleted paper and get it back with undo, at the same place.
#[gpui::test]
fn delete_and_undo_work_in_each_kind_of_search(cx: &mut TestAppContext) {
    use zn_ui_state::QuickSearchMode;
    let mut r = app_rig(300, cx);
    let results = shown;
    for mode in QuickSearchMode::ALL {
        r.state.update(r.cx, |st, cx| {
            st.set_qmode(*mode, cx);
            st.set_filter_query("calibration".into(), cx);
        });
        calm(&mut r);
        let before = results(&r);
        assert!((10..200).contains(&before.len()), "{mode:?}: {}", before.len());
        let gone = before[before.len() / 2].clone();
        r.state.update(r.cx, |st, cx| st.set_items_deleted(std::slice::from_ref(&gone), true, cx));
        calm(&mut r);
        let rest: Vec<String> = before.iter().filter(|key| **key != gone).cloned().collect();
        let mut left = results(&r);
        if *mode == QuickSearchMode::Semantic {
            // Without the paper, the others are ranked anew.
            left.sort_by_key(|key| rest.iter().position(|known| known == key));
        }
        assert_eq!(left, rest, "{mode:?}: deleted");
        r.state.update(r.cx, |st, cx| {
            st.undo(cx);
        });
        calm(&mut r);
        assert_eq!(results(&r), before, "{mode:?}: undone");
    }
}

#[gpui::test]
fn the_selected_paper_is_in_sight_in_the_other_view(cx: &mut TestAppContext) {
    use zn_ui_state::ViewMode;
    let mut r = app_rig(1500, cx);
    for (mode, at) in [(ViewMode::Table, 300), (ViewMode::Cards, 1100), (ViewMode::Table, 5), (ViewMode::Cards, 700)] {
        let key = r.cx.read(|cx| r.state.read(cx).items[at].key.clone());
        r.state.update(r.cx, |st, cx| {
            st.reveal_item(&key, cx);
        });
        calm(&mut r);
        r.state.update(r.cx, |st, cx| st.set_view_mode(mode, cx));
        calm(&mut r);
        assert!(in_sight(&r, &key), "{mode:?}, {at}");
    }
}

/// In groups, too, a click on another column sorts the papers.
#[gpui::test]
fn every_kind_of_group_is_sorted_by_another_column(cx: &mut TestAppContext) {
    use zn_ui_state::{MenuAction, SortDir};
    let mut r = app_rig(300, cx);
    r.state.update(r.cx, |st, cx| {
        // Many papers in each month, added and changed at different times.
        let time = "'2026-0' || (1 + rowid % 3) || '-' || printf('%02d', 1 + rowid * 7 % 28) || 'T10:00:' || printf('%02d', rowid * 13 % 60) || 'Z'";
        st.db().execute(&format!("UPDATE items SET date_added = {time}, date_modified = {time}"), &[]).unwrap();
        st.reload_all_async(cx);
    });
    calm(&mut r);
    for group in GroupBy::ALL {
        r.state.update(r.cx, |st, cx| st.set_group_by(*group, cx));
        for dir in [SortDir::Asc, SortDir::Desc] {
            let sort = MenuAction::SetSortLevel { index: usize::from(*group != GroupBy::None), key: "title".into(), dir };
            r.state.update(r.cx, |st, cx| st.run_menu_action(sort, cx));
            calm(&mut r);
            let titles: Vec<String> = r.cx.read(|cx| r.state.read(cx).items.iter().map(|item| item.title.to_lowercase()).collect());
            let groups = r.cx.read(|cx| zn_ui_list::displayed_groups(r.state.read(cx)));
            let mut rest = &titles[..];
            for (name, count) in groups {
                let (here, others) = rest.split_at(count as usize);
                let sorted = here.is_sorted_by(|a, b| if dir == SortDir::Asc { a <= b } else { a >= b });
                assert!(sorted, "{group:?}, {name:?}, {dir:?}: {here:#?}");
                rest = others;
            }
            assert!(rest.is_empty() || *group == GroupBy::None);
            assert!(rest.is_sorted_by(|a, b| if dir == SortDir::Asc { a <= b } else { a >= b }));
        }
    }
}

/// New results start with the best one. After the search, and in another order, the selected paper is in sight.
#[gpui::test]
fn the_selected_paper_stays_in_sight_after_a_search_and_in_another_order(cx: &mut TestAppContext) {
    use zn_ui_state::{SortDir, SortLevel, ViewMode};
    let mut r = app_rig(3000, cx);
    for mode in [ViewMode::Cards, ViewMode::Table] {
        r.state.update(r.cx, |st, cx| {
            st.set_view_mode(mode, cx);
            st.set_sort_levels(vec![SortLevel { key: "year".into(), dir: SortDir::Desc }], cx);
            st.set_group_by(GroupBy::Year, cx);
        });
        calm(&mut r);
        // A paper near the top of the list that is at its top.
        let near = r.cx.read(|cx| r.state.read(cx).items[2].key.clone());
        r.state.update(r.cx, |st, cx| st.select_item(near.clone(), 2, false, false, cx));
        for dir in [SortDir::Asc, SortDir::Desc] {
            r.state.update(r.cx, |st, cx| st.set_sort_levels(vec![SortLevel { key: "title".into(), dir }], cx));
            calm(&mut r);
            assert!(in_sight(&r, &near), "{mode:?}: from the top, {dir:?}");
        }
        r.state.update(r.cx, |st, cx| st.set_group_by(GroupBy::Year, cx));
        calm(&mut r);
        select_in_the_middle(&mut r);
        r.state.update(r.cx, |st, cx| st.set_filter_query("calibration".into(), cx));
        calm(&mut r);
        let (found, last) = r.cx.read(|cx| {
            let st = r.state.read(cx);
            (st.items.len(), st.items.last().unwrap().key.clone())
        });
        assert!((10..600).contains(&found), "{found}");
        let first = r.cx.read(|cx| r.state.read(cx).items[0].key.clone());
        assert_eq!(first_paper(&r), Some((first, 0.)), "{mode:?}: the results start at the top");

        r.state.update(r.cx, |st, cx| st.select_item(last.clone(), found - 1, false, false, cx));
        r.state.update(r.cx, |st, cx| st.set_filter_query(String::new(), cx));
        calm(&mut r);
        assert!(in_sight(&r, &last), "{mode:?}: after the search");

        // Another order of the same results goes to the selected one.
        r.state.update(r.cx, |st, cx| st.set_filter_query("calibration".into(), cx));
        calm(&mut r);
        for dir in [SortDir::Desc, SortDir::Asc] {
            r.state.update(r.cx, |st, cx| st.set_sort_levels(vec![SortLevel { key: "title".into(), dir }], cx));
            calm(&mut r);
            assert!(in_sight(&r, &last), "{mode:?}: sorted in a search, {dir:?}");
        }
        r.state.update(r.cx, |st, cx| st.set_filter_query(String::new(), cx));
        r.state.update(r.cx, |st, cx| st.set_group_by(GroupBy::None, cx));
        calm(&mut r);
        assert!(in_sight(&r, &last), "{mode:?}: without groups");
        r.state.update(r.cx, |st, cx| st.set_sort_levels(vec![SortLevel { key: "title".into(), dir: SortDir::Asc }], cx));
        calm(&mut r);
        assert!(in_sight(&r, &last), "{mode:?}: sorted by title");
    }
}

/// The list as the app opens it: with the first page at once and the rest in the background.
fn app_rig<'a>(items: usize, cx: &'a mut TestAppContext) -> Rig<'a> {
    let fixture = seed_large_library(items).expect("seed temp library");
    let env = EnvIsolationGuard::enter(Some(&fixture));
    let mut app_state = AppState::open_fast(Some(fixture.db_path_str().unwrap().to_owned()), false).expect("open");
    app_state.ask_before_trash = false;
    cx.executor().allow_parking();
    cx.update(|cx| cx.set_global(app_state.build_theme_tokens()));
    let state = cx.update(|cx| cx.new(|_| app_state));
    let st = state.clone();
    let (view, vcx) = cx.add_window_view(move |_, cx| ItemsPaneView::new(st, cx));
    let mut r = Rig { cx: vcx, view, state, _fixture: fixture, _env: env };
    r.wait_for_full_load();
    r
}

/// Selects the paper in the middle and scrolls a little, so that the list is between two rows.
fn select_in_the_middle(r: &mut Rig) -> String {
    let key = r.cx.read(|cx| {
        let st = r.state.read(cx);
        st.items[st.items.len() / 2].key.clone()
    });
    r.state.update(r.cx, |st, cx| {
        st.reveal_item(&key, cx);
    });
    calm(r);
    r.cx.simulate_event(gpui::ScrollWheelEvent {
        position: point(px(300.), px(400.)),
        delta: ScrollDelta::Pixels(point(px(0.), px(250.))),
        ..Default::default()
    });
    calm(r);
    let list = r.cx.read(|cx| gpui::Focusable::focus_handle(r.view.read(cx), cx));
    r.cx.update(|window, cx| list.focus(window, cx));
    key
}

fn first_paper(r: &Rig) -> Option<(String, f32)> {
    r.cx.read(|cx| r.view.read(cx).first_paper_shown(cx))
}

fn in_sight(r: &Rig, key: &str) -> bool {
    let first = first_paper(r).expect("a paper").0;
    r.cx.read(|cx| {
        let st = r.state.read(cx);
        let at = |key: &str| st.items.iter().position(|item| item.key == key).expect("listed");
        let fit = if st.view_mode == zn_ui_state::ViewMode::Cards { 9 } else { 32 };
        (at(&first)..at(&first) + fit).contains(&at(key))
    })
}

fn calm(r: &mut Rig) {
    for _ in 0..3 {
        r.state.update(r.cx, |st, cx| st.poll_service_events(cx));
        r.settle();
        std::thread::sleep(Duration::from_millis(5));
    }
    r.wait_for_full_load_quietly();
    r.settle();
}

impl Rig<'_> {
    fn wait_for_full_load_quietly(&mut self) {
        for _ in 0..200 {
            self.state.update(self.cx, |st, cx| st.poll_service_events(cx));
            self.cx.run_until_parked();
            if self.cx.read(|cx| { let st = self.state.read(cx); !st.search_pending && st.items.len() as i64 == st.total_items }) {
                return;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
    }
}
