//! Items and most sidebar entries react when the mouse button goes down. Everything else, and
//! everything inside them that can be clicked, waits for the release.

use std::cell::RefCell;
use std::rc::Rc;

use gpui::{
    AppContext as _, ClickEvent, ClickTiming, Context, Empty, InteractiveElement as _, IntoElement,
    Modifiers, MouseButton, MouseDownEvent, MouseUpEvent, ParentElement as _, Pixels, Point, Render,
    StatefulInteractiveElement as _, Styled as _, TestAppContext, TouchEvent, TouchId, TouchPhase,
    VisualTestContext, Window, div, point, px, size,
};
use zn_test_fixtures::{EnvIsolationGuard, TempLibraryFixture};
use zn_ui_chrome::SidebarView;
use zn_ui_list::ItemsPaneView;
use zn_ui_state::{AppState, GroupBy, LibraryView, ViewMode};

type Log = Rc<RefCell<Vec<&'static str>>>;

struct Areas(Log);

impl Render for Areas {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        let area = |id: &'static str| {
            let log = self.0.clone();
            div()
                .id(id)
                .debug_selector(move || id.into())
                .size(px(40.))
                .on_click(move |_: &ClickEvent, _, cx| {
                    log.borrow_mut().push(id);
                    if id.starts_with("stop") {
                        cx.stop_propagation();
                    }
                })
        };
        let press = |id| area(id).click_timing(ClickTiming::Press);
        div()
            .child(area("plain"))
            .child(press("press"))
            .child(press("stop-press"))
            .child(
                press("row")
                    .on_drag((), |_, _, _, cx| cx.new(|_| Empty))
                    .child(area("stop-button").size(px(20.))),
            )
    }
}

fn center(cx: &mut VisualTestContext, selector: &'static str) -> Point<Pixels> {
    cx.debug_bounds(selector).expect(selector).center()
}

fn areas(cx: &mut TestAppContext) -> (Log, &mut VisualTestContext) {
    let log = Log::default();
    let seen = log.clone();
    let (_, cx) = cx.add_window_view(move |_, _| Areas(seen));
    cx.run_until_parked();
    (log, cx)
}

#[gpui::test]
fn only_an_element_that_asks_for_it_clicks_on_press(cx: &mut TestAppContext) {
    let (log, cx) = areas(cx);
    let mut click = |target: &'static str, drop_on: &'static str, modifiers: Modifiers, count| {
        let (at, end) = (center(cx, target), center(cx, drop_on));
        cx.simulate_event(MouseDownEvent {
            button: MouseButton::Left,
            position: at,
            modifiers,
            click_count: count,
            first_mouse: false,
        });
        let on_press = log.take();
        if at != end {
            cx.simulate_mouse_move(end, MouseButton::Left, modifiers);
        }
        cx.simulate_event(MouseUpEvent {
            button: MouseButton::Left,
            position: end,
            modifiers,
            click_count: count,
        });
        (on_press, log.take())
    };
    let none = Modifiers::default();
    assert_eq!(click("plain", "plain", none, 1), (vec![], vec!["plain"]));
    // Moving away still cancels a click that waits for the release.
    assert_eq!(click("plain", "press", none, 1), (vec![], vec![]));
    assert_eq!(click("press", "press", none, 1), (vec!["press"], vec![]));
    assert_eq!(click("press", "plain", none, 1), (vec!["press"], vec![]));
    // The second click of two, and a click with a modifier.
    assert_eq!(click("press", "press", none, 2), (vec![], vec!["press"]));
    let control = Modifiers::control();
    assert_eq!(click("press", "press", control, 1), (vec![], vec!["press"]));
    // A button in a row, and dragging the row by it.
    assert_eq!(
        click("stop-button", "stop-button", none, 1),
        (vec![], vec!["stop-button"])
    );
    assert_eq!(click("stop-button", "plain", none, 1), (vec![], vec![]));
}

#[gpui::test]
fn a_tap_after_a_mouse_click_still_clicks(cx: &mut TestAppContext) {
    let (log, cx) = areas(cx);
    let tap = |cx: &mut VisualTestContext, position: Point<Pixels>| {
        for phase in [TouchPhase::Started, TouchPhase::Ended] {
            cx.simulate_event(TouchEvent {
                id: TouchId(1),
                phase,
                position,
                predicted_position: None,
                force: None,
            });
        }
    };
    for clicked in ["stop-press", "stop-button", "press"] {
        let at = center(cx, clicked);
        cx.simulate_click(at, Modifiers::default());
        assert_eq!(log.take(), [clicked]);
        for tapped in ["stop-press", "stop-button", "press", "plain"] {
            let at = center(cx, tapped);
            tap(cx, at);
            // Nothing may be left over for the next event.
            cx.simulate_mouse_move(at + point(px(1.), px(1.)), None, Modifiers::default());
            assert_eq!(log.take(), [tapped], "tap after a click on {clicked}");
        }
    }
}

fn redraw(cx: &mut VisualTestContext) {
    cx.run_until_parked();
    cx.update(|window, cx| {
        window.refresh();
        window.draw(cx).clear(cx);
    });
}

#[gpui::test]
fn pressing_a_card_or_a_row_selects_the_item(cx: &mut TestAppContext) {
    let fixture = TempLibraryFixture::seeded("press-selects").expect("fixture");
    let _env = EnvIsolationGuard::enter(Some(&fixture));
    let app = AppState::open(Some(fixture.db_path_str().unwrap().to_owned()), false).expect("open");
    cx.update(|cx| cx.set_global(app.build_theme_tokens()));
    let state = cx.update(|cx| cx.new(|_| app));
    let st = state.clone();
    let (_, cx) = cx.add_window_view(move |_, cx| ItemsPaneView::new(st, cx));
    cx.simulate_resize(size(px(900.), px(700.)));
    let selected = |cx: &mut VisualTestContext| cx.read(|cx| state.read(cx).selected_keys.clone());
    for (mode, first, second, third) in [
        (ViewMode::Table, "table-row-0", "table-row-1", "table-row-2"),
        (ViewMode::Cards, "card-surface-0", "card-surface-1", "card-surface-2"),
    ] {
        state.update(cx, |st, cx| {
            st.view_mode = mode;
            st.show_card_star = true;
            st.set_group_by(GroupBy::None, cx);
            st.clear_selection(cx);
            cx.notify();
        });
        for _ in 0..100 {
            state.update(cx, |st, cx| st.poll_service_events(cx));
            redraw(cx);
            if cx.debug_bounds(third).is_some() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        let keys = cx.read(|cx| {
            let st = state.read(cx);
            [st.items[0].key.clone(), st.items[1].key.clone()]
        });
        let (a, b) = (center(cx, first), center(cx, second));
        let none = Modifiers::default();

        cx.simulate_mouse_down(a, MouseButton::Left, none);
        assert_eq!(selected(cx), [keys[0].clone()], "{first}: on press");
        cx.simulate_mouse_up(a, MouseButton::Left, none);
        assert_eq!(selected(cx), [keys[0].clone()], "{first}: after release");

        // A second item is added on release, and pressing one of the two keeps both for a drag.
        cx.simulate_mouse_down(b, MouseButton::Left, Modifiers::control());
        assert_eq!(selected(cx).len(), 1, "{second}: not before the release");
        cx.simulate_mouse_up(b, MouseButton::Left, Modifiers::control());
        assert_eq!(selected(cx).len(), 2);
        redraw(cx);
        cx.simulate_mouse_down(b, MouseButton::Left, none);
        assert_eq!(selected(cx).len(), 2, "{second}: still both on press");
        cx.simulate_mouse_up(b, MouseButton::Left, none);
        assert_eq!(selected(cx), [keys[1].clone()]);

        // Dragging a third item does not deselect the two.
        cx.simulate_click(a, Modifiers::control());
        redraw(cx);
        let c = center(cx, third);
        cx.simulate_mouse_down(c, MouseButton::Left, none);
        cx.simulate_mouse_move(c + point(px(0.), px(30.)), MouseButton::Left, none);
        assert!(cx.update(|_, cx| cx.has_active_drag()));
        cx.simulate_mouse_up(c, MouseButton::Left, none);
        assert_eq!(selected(cx).len(), 2, "{third}: dragged");
    }

    // Dragging a card by its star neither stars nor selects it.
    state.update(cx, |st, cx| st.clear_selection(cx));
    redraw(cx);
    let starred = |cx: &mut VisualTestContext| {
        cx.read(|cx| {
            let tags = state.read(cx).items[0].tags.clone().unwrap_or_default();
            tags.iter().any(|t| t.tag == "Starred")
        })
    };
    let before = starred(cx);
    let star = center(cx, "card-star-0");
    let away = star + point(px(-60.), px(60.));
    cx.simulate_mouse_down(star, MouseButton::Left, Modifiers::default());
    cx.simulate_mouse_move(away, MouseButton::Left, Modifiers::default());
    assert!(cx.update(|_, cx| cx.has_active_drag()), "the card is dragged");
    cx.simulate_mouse_up(away, MouseButton::Left, Modifiers::default());
    assert_eq!(starred(cx), before);
    assert!(selected(cx).is_empty());
}

#[gpui::test]
fn a_collection_opens_on_release_and_other_sidebar_entries_on_press(cx: &mut TestAppContext) {
    let fixture = TempLibraryFixture::seeded("press-opens").expect("fixture");
    let _env = EnvIsolationGuard::enter(Some(&fixture));
    let app = AppState::open(Some(fixture.db_path_str().unwrap().to_owned()), false).expect("open");
    cx.update(|cx| cx.set_global(app.build_theme_tokens()));
    let state = cx.update(|cx| cx.new(|_| app));
    let st = state.clone();
    let (_, cx) = cx.add_window_view(move |_, cx| SidebarView::new(st, cx));
    cx.simulate_resize(size(px(260.), px(700.)));
    redraw(cx);
    let view = |cx: &mut VisualTestContext| cx.read(|cx| state.read(cx).view.clone());
    let none = Modifiers::default();

    let trash = center(cx, "nav-trash");
    cx.simulate_mouse_down(trash, MouseButton::Left, none);
    assert_eq!(view(cx), LibraryView::Trash);
    cx.simulate_mouse_up(trash, MouseButton::Left, none);
    assert_eq!(view(cx), LibraryView::Trash);

    // Dragging a collection to move it does not open it.
    let collection = center(cx, "col-row-0");
    let away = collection + point(px(0.), px(40.));
    cx.simulate_mouse_down(collection, MouseButton::Left, none);
    cx.simulate_mouse_move(away, MouseButton::Left, none);
    assert!(cx.update(|_, cx| cx.has_active_drag()), "the collection is dragged");
    assert_eq!(view(cx), LibraryView::Trash);
    // Trash takes no collections, so nothing moves.
    cx.simulate_mouse_move(trash, MouseButton::Left, none);
    cx.simulate_mouse_up(trash, MouseButton::Left, none);
    assert_eq!(view(cx), LibraryView::Trash);
    cx.simulate_click(collection, none);
    assert!(matches!(view(cx), LibraryView::Collection(_)));
}
