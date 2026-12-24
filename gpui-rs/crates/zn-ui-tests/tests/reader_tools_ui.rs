//! Headless UI tests for the reader's annotation tools, with real mouse events.

use std::time::Duration;

use gpui::{
    AppContext as _, Bounds, Entity, Modifiers, MouseButton, MouseDownEvent, Pixels,
    Point, TestAppContext, VisualTestContext, point, px, size,
};
use zn_test_fixtures::{EnvIsolationGuard, TempLibraryFixture, find_repo_demo_pdf, seed_keys};
use zn_ui_reader::ReaderView;
use zn_ui_state::AppState;

const ATT: &str = seed_keys::ATT_LANCET_PDF;

struct Rig<'a> {
    cx: &'a mut VisualTestContext,
    state: Entity<AppState>,
    reader: Entity<ReaderView>,
    _fixture: TempLibraryFixture,
    _env: EnvIsolationGuard,
}

fn open<'a>(cx: &'a mut TestAppContext, label: &str) -> Rig<'a> {
    let fixture = TempLibraryFixture::seeded(label).expect("fixture");
    let env = EnvIsolationGuard::enter(Some(&fixture));
    cx.executor().allow_parking();
    let app = AppState::open(Some(fixture.db_path_str().unwrap().to_owned()), false).expect("open");
    cx.update(|cx| cx.set_global(app.build_theme_tokens()));
    let state = cx.update(|cx| cx.new(|_| app));
    let pdf = find_repo_demo_pdf().map(|p| p.to_string_lossy().into_owned());
    let st = state.clone();
    let (reader, vcx) = cx.add_window_view(move |_, cx| {
        ReaderView::new(ATT.into(), "Sample Article".into(), pdf, st, cx)
    });
    vcx.simulate_resize(size(px(1300.), px(900.)));
    let mut rig = Rig {
        cx: vcx,
        state,
        reader,
        _fixture: fixture,
        _env: env,
    };
    rig.wait_ready();
    rig.reader.update(rig.cx, |v, cx| {
        v.set_reading_view(false, cx);
        v.set_sidebar_open_for_test(false, cx);
    });
    rig.draw();
    rig
}

impl Rig<'_> {
    fn wait_ready(&mut self) {
        for _ in 0..50 {
            self.cx.run_until_parked();
            if self.cx.read(|cx| self.reader.read(cx).is_ready_for_test()) {
                return;
            }
            self.cx.executor().advance_clock(Duration::from_millis(100));
        }
        panic!("the PDF should finish loading");
    }

    fn draw(&mut self) {
        for _ in 0..2 {
            self.cx.update(|window, cx| {
                window.refresh();
                let clear = window.draw(cx);
                clear.clear(cx);
            });
            self.cx.run_until_parked();
        }
    }

    fn bounds(&mut self, selector: &'static str) -> Bounds<Pixels> {
        self.cx
            .debug_bounds(selector)
            .unwrap_or_else(|| panic!("{selector} is shown"))
    }

    fn press(&mut self, position: Point<Pixels>, button: MouseButton) {
        self.cx.simulate_event(MouseDownEvent {
            position,
            modifiers: Modifiers::default(),
            button,
            click_count: 1,
            first_mouse: false,
        });
        self.draw();
    }

    fn release(&mut self, at: Point<Pixels>) {
        self.cx
            .simulate_mouse_up(at, MouseButton::Left, Modifiers::default());
        self.draw();
    }

    fn click(&mut self, at: Point<Pixels>) {
        self.press(at, MouseButton::Left);
        self.release(at);
    }

    fn drag(&mut self, from: Point<Pixels>, to: Point<Pixels>) {
        self.press(from, MouseButton::Left);
        self.cx
            .simulate_mouse_move(to, MouseButton::Left, Modifiers::default());
        self.draw();
        self.release(to);
    }

    /// The window position of a point of the first page (page fractions).
    fn on_page(&mut self, x: f32, y: f32) -> Point<Pixels> {
        let page = self
            .cx
            .read(|cx| self.reader.read(cx).page_bounds_for_test(0))
            .expect("the first page is shown");
        point(
            page.left() + page.size.width * x,
            page.top() + page.size.height * y,
        )
    }

    fn color(&self) -> &'static str {
        self.cx.read(|cx| self.reader.read(cx).tool_color_for_test())
    }

    fn open_card(&self) -> Option<(String, bool)> {
        self.cx.read(|cx| self.reader.read(cx).annotation_card_for_test())
    }
}

#[gpui::test]
fn right_click_on_the_color_button_lists_all_colors(cx: &mut TestAppContext) {
    let mut rig = open(cx, "reader-tool-colors");
    assert_eq!(rig.color(), "Yellow");
    let button = rig.bounds("reader-tool-color").center();
    rig.press(button, MouseButton::Right);
    assert_eq!(rig.color(), "Yellow", "opening the list changes nothing");
    let blue = rig.bounds("reader-tool-color-Blue").center();
    rig.click(blue);
    assert_eq!(rig.color(), "Blue", "the button behind the list does not step on");
    assert!(rig.cx.debug_bounds("reader-tool-color-Blue").is_none(), "the list closed");

    rig.click(button);
    assert_eq!(rig.color(), "Purple", "a left click still takes the next color, once");

    rig.press(button, MouseButton::Right);
    let page = rig.on_page(0.03, 0.12);
    rig.click(page);
    assert!(
        rig.cx.debug_bounds("reader-tool-color-Blue").is_none(),
        "a click elsewhere closes the list"
    );
}

#[gpui::test]
fn a_drawn_area_opens_its_comment_on_click_with_the_tool_on_or_off(cx: &mut TestAppContext) {
    let mut rig = open(cx, "reader-area-click");
    let tool = rig.bounds("reader-tool-area").center();
    rig.click(tool);
    let (a, b) = (rig.on_page(0.02, 0.10), rig.on_page(0.30, 0.25));
    rig.drag(a, b);
    let areas = rig
        .cx
        .read(|cx| rig.reader.read(cx).annotations_for_test())
        .into_iter()
        .filter(|a| a.annotation_type == "image")
        .collect::<Vec<_>>();
    assert_eq!(areas.len(), 1);
    assert_eq!(rig.open_card(), None);

    // The tool stays on after drawing.
    let inside = rig.on_page(0.03, 0.12);
    rig.click(inside);
    assert_eq!(rig.open_card(), Some((areas[0].id.clone(), true)));

    // A comment typed there is kept when a click elsewhere closes the card.
    rig.cx.simulate_input("axis is wrong");
    let outside = rig.on_page(0.97, 0.06);
    rig.click(outside);
    assert_eq!(rig.open_card(), None);
    let saved = rig.cx.read(|cx| rig.reader.read(cx).annotations_for_test());
    let area = saved.iter().find(|a| a.id == areas[0].id).expect("area");
    assert_eq!(area.comment, "axis is wrong");

    rig.click(tool);
    let inside = rig.on_page(0.03, 0.12);
    rig.click(inside);
    assert_eq!(rig.open_card(), Some((areas[0].id.clone(), true)));
    let all = rig.cx.read(|cx| rig.reader.read(cx).annotations_for_test());
    assert_eq!(all.len(), saved.len(), "clicking draws nothing");

    // The card's own button and closing the document keep what was typed too.
    let comment = |rig: &Rig| {
        let rows = rig.cx.read(|cx| rig.state.read(cx).reader_annotations(ATT));
        rows.expect("annotations")
            .iter()
            .find(|row| row["id"] == areas[0].id.as_str())
            .map(|row| row["comment"].as_str().unwrap_or_default().to_owned())
    };
    rig.cx.simulate_input(" indeed");
    let close = rig.bounds("ann-pop-close").center();
    rig.click(close);
    assert_eq!(rig.open_card(), None);
    let by_button = comment(&rig).expect("area is saved");
    assert!(by_button.contains("indeed"), "{by_button}");

    let inside = rig.on_page(0.03, 0.12);
    rig.click(inside);
    assert_eq!(rig.open_card(), Some((areas[0].id.clone(), true)));
    rig.cx.simulate_input(" at last");
    let reader = rig.reader.downgrade();
    rig.cx.update(|window, _| window.remove_window());
    let Rig { cx, state, reader: open, _fixture, _env } = rig;
    drop(open);
    state.update(cx, |_, cx| cx.notify()); // closed views are released with the next update
    cx.run_until_parked();
    assert!(reader.upgrade().is_none(), "the document is closed");
    let rows = cx.read(|cx| state.read(cx).reader_annotations(ATT)).expect("annotations");
    assert!(
        rows.iter().any(|row| row["comment"].as_str().is_some_and(|c| c.contains("at last"))),
        "{rows:?}"
    );
}
