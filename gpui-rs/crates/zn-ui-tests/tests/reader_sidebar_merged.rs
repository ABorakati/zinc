//! Headless UI tests for the PDF reader's sidebar and document scrollbars.
//!
//! Opens the demo PDF in a real `ReaderView` window, verifies all 8 sidebar tabs sit on one row
//! inside the left sidebar with a divider between navigation tabs and the former right-panel tabs,
//! clicks each former right-panel tab through the left sidebar, and confirms no right panel exists.

use std::time::Duration;

use gpui::{
    AppContext as _, Bounds, Entity, IntoElement, Modifiers, MouseButton, Pixels, TestAppContext,
    VisualTestContext, point, px, size,
};
use zn_ui_reader::{ReaderSession, ReaderView, RightPanelAction, RightPanelTab, SidebarTab};
use zn_ui_state::AppState;
use zn_test_fixtures::{EnvIsolationGuard, TempLibraryFixture, find_repo_demo_pdf, seed_keys};

const WINDOW_W: f32 = 1200.0;
const WINDOW_H: f32 = 800.0;
const SIDEBAR_W: f32 = 236.0;

struct Rig<'a> {
    cx: &'a mut VisualTestContext,
    reader: Entity<ReaderView>,
    _fixture: TempLibraryFixture,
    _env: EnvIsolationGuard,
}

fn open_reader_rig<'a>(cx: &'a mut TestAppContext, label: &str, scroll_mode: &str) -> Rig<'a> {
    let fixture = TempLibraryFixture::seeded(label).expect("seeded fixture");
    let env = EnvIsolationGuard::enter(Some(&fixture));
    let pdf = find_repo_demo_pdf()
        .expect("demo-article.pdf must exist in the repository")
        .to_string_lossy()
        .into_owned();

    cx.executor().allow_parking();
    let mut app_state = AppState::open(Some(fixture.db_path_str().unwrap().to_owned()), false)
        .expect("open temp library");
    app_state.reader_scroll_mode = scroll_mode.to_owned();
    cx.update(|cx| cx.set_global(app_state.build_theme_tokens()));
    let state = cx.update(|cx| cx.new(|_| app_state));
    let st = state.clone();
    let (reader, vcx) = cx.add_window_view(move |_, cx| {
        ReaderView::new(
            seed_keys::ATT_LANCET_PDF.to_owned(),
            "Full Text PDF".to_owned(),
            Some(pdf),
            st,
            cx,
        )
    });
    vcx.simulate_resize(size(px(WINDOW_W), px(WINDOW_H)));

    let mut rig = Rig {
        cx: vcx,
        reader,
        _fixture: fixture,
        _env: env,
    };

    for _ in 0..50 {
        rig.cx.run_until_parked();
        if rig.cx.read(|cx| rig.reader.read(cx).is_ready_for_test()) {
            break;
        }
        rig.cx.executor().advance_clock(Duration::from_millis(100));
    }
    assert!(
        rig.cx.read(|cx| rig.reader.read(cx).is_ready_for_test()),
        "the demo PDF should finish loading"
    );

    rig.reader.update(rig.cx, |v, cx| {
        v.set_reading_view(false, cx);
        v.set_sidebar_open_for_test(true, cx);
    });
    rig.settle();
    rig
}

impl Rig<'_> {
    fn redraw(&mut self) {
        let v = self.reader.clone();
        self.cx.draw(
            point(px(0.), px(0.)),
            size(px(WINDOW_W), px(WINDOW_H)),
            move |_, _| v.into_element(),
        );
    }

    fn settle(&mut self) {
        self.cx.executor().advance_clock(Duration::from_millis(50));
        self.cx.run_until_parked();
        self.redraw();
    }

    fn tab_bounds(&self, tab_id: &str) -> Bounds<Pixels> {
        self.cx
            .read(|cx| self.reader.read(cx).sidebar_tab_bounds_for_test(tab_id))
            .unwrap_or_else(|| panic!("left sidebar tab '{tab_id}' should be painted"))
    }

    fn pane_bounds(&self) -> Bounds<Pixels> {
        self.cx
            .read(|cx| self.reader.read(cx).pane_bounds_for_test())
            .expect("PDF canvas pane bounds should be painted")
    }

    fn click_sidebar_tab(&mut self, tab_id: &str) {
        let center = self.tab_bounds(tab_id).center();
        self.cx
            .simulate_mouse_down(center, MouseButton::Left, Modifiers::default());
        self.cx
            .simulate_mouse_up(center, MouseButton::Left, Modifiers::default());
        self.settle();
    }
}

#[gpui::test]
fn left_sidebar_opens_each_former_right_panel_tab_and_no_right_panel_exists(
    cx: &mut TestAppContext,
) {
    let mut r = open_reader_rig(cx, "reader-sidebar-merged", "vertical");

    // All 8 tabs must be painted on a single row inside the left sidebar.
    let mut row_y: Option<f32> = None;
    let mut prev_right = 0.0f32;
    for &tab in SidebarTab::ALL {
        let b = r.tab_bounds(tab.id());
        let x = f32::from(b.origin.x);
        let y = f32::from(b.origin.y);
        let w = f32::from(b.size.width);
        let h = f32::from(b.size.height);
        assert!(w >= 24.0 && h >= 24.0, "tab '{}' too small: {w}x{h}", tab.id());
        assert!(
            x >= 0.0 && x + w <= SIDEBAR_W,
            "tab '{}' overflows left sidebar width ({SIDEBAR_W}): [{x}, {})",
            tab.id(),
            x + w
        );
        if let Some(ry) = row_y {
            assert!(
                (y - ry).abs() < 1.5,
                "tab '{}' wrapped off the single tab row ({y} vs {ry})",
                tab.id()
            );
        } else {
            row_y = Some(y);
        }
        assert!(
            x >= prev_right,
            "tab '{}' overlaps previous tab ({x} < {prev_right})",
            tab.id()
        );
        prev_right = x + w;
    }

    // Visual divider separates the navigation group from the former right-panel group.
    let find_b = r.tab_bounds(SidebarTab::FindResults.id());
    let refs_b = r.tab_bounds(SidebarTab::References.id());
    let divider_gap = f32::from(refs_b.origin.x) - f32::from(find_b.origin.x + find_b.size.width);
    assert!(
        divider_gap >= 4.0,
        "expected a visual divider gap between Find and References tabs, got {divider_gap}px"
    );

    // Click each former right-panel tab in the left sidebar and verify it renders with no right panel.
    for tab in [
        SidebarTab::References,
        SidebarTab::CitedBy,
        SidebarTab::Figures,
        SidebarTab::Info,
    ] {
        r.click_sidebar_tab(tab.id());
        let active = r.cx.read(|cx| r.reader.read(cx).sidebar_tab_id_for_test());
        assert_eq!(active, tab.id(), "clicking '{}' should activate that sidebar tab", tab.id());

        let pane = r.pane_bounds();
        let pane_x = f32::from(pane.origin.x);
        let pane_right = f32::from(pane.origin.x + pane.size.width);
        assert!(
            (pane_x - SIDEBAR_W).abs() <= 2.0,
            "on tab '{}', PDF pane should start right after the left sidebar ({SIDEBAR_W}), got {pane_x}",
            tab.id()
        );
        assert!(
            (pane_right - WINDOW_W).abs() <= 2.0,
            "on tab '{}', no right panel may reserve width on the right edge ({WINDOW_W}), got {pane_right}",
            tab.id()
        );
    }

    // Closing the left sidebar gives the PDF canvas the full window width (still no right panel).
    r.reader.update(r.cx, |v, cx| v.set_sidebar_open_for_test(false, cx));
    r.settle();
    assert!(!r.cx.read(|cx| r.reader.read(cx).sidebar_open_for_test()));
    let full_pane = r.pane_bounds();
    assert!(f32::from(full_pane.origin.x).abs() <= 2.0);
    assert!((f32::from(full_pane.size.width) - WINDOW_W).abs() <= 2.0);

    // Actions that used to open a right-panel tab now open the left sidebar on that tab.
    r.reader.update(r.cx, |v, cx| v.show_reference_in_sidebar_for_test(1, cx));
    r.settle();
    assert!(r.cx.read(|cx| r.reader.read(cx).sidebar_open_for_test()));
    assert_eq!(
        r.cx.read(|cx| r.reader.read(cx).sidebar_tab_id_for_test()),
        "references"
    );

    r.reader.update(r.cx, |v, cx| {
        v.set_sidebar_open_for_test(false, cx);
        v.right_panel_action_for_test(RightPanelAction::SwitchTab(RightPanelTab::Figures), cx);
    });
    r.settle();
    assert!(r.cx.read(|cx| r.reader.read(cx).sidebar_open_for_test()));
    assert_eq!(
        r.cx.read(|cx| r.reader.read(cx).sidebar_tab_id_for_test()),
        "figures"
    );
}

#[gpui::test]
fn drag_reader_scrollbar_in_pdf_and_reading_view(cx: &mut TestAppContext) {
    let mut r = open_reader_rig(cx, "reader-scrollbar", "vertical");
    let pane = r.pane_bounds();
    let track = point(pane.right() - px(7.), pane.center().y);
    // Drift out of the strip while dragging, then release over the document.
    let bottom = point(track.x - px(80.), pane.bottom() - px(1.));
    for reading in [false, true] {
        r.reader
            .update(r.cx, |v, cx| v.set_reading_view(reading, cx));
        r.settle();
        let offset = |r: &Rig<'_>| {
            r.cx.read(|cx| {
                let view = r.reader.read(cx);
                if reading {
                    view.reading_scroll_y_for_test()
                } else {
                    view.nav_location_for_test().1
                }
            })
        };
        r.cx.simulate_mouse_down(track, MouseButton::Left, Modifiers::default());
        r.settle();
        let middle = offset(&r);
        assert!(middle > 0., "track press should jump, reading={reading}");
        r.cx.simulate_mouse_move(bottom, Some(MouseButton::Left), Modifiers::default());
        r.settle();
        let end = offset(&r);
        assert!(end > middle, "drag should scroll, reading={reading}");
        r.cx.simulate_mouse_up(bottom, MouseButton::Left, Modifiers::default());
        r.cx.simulate_mouse_move(track, None, Modifiers::default());
        r.settle();
        assert_eq!(offset(&r), end, "release should end the drag");
        r.cx.simulate_event(gpui::ScrollEvent {
            position: track,
            delta: gpui::ScrollDelta::Pixels(point(px(0.), px(200.))),
            ..Default::default()
        });
        r.settle();
        assert!(offset(&r) < end, "the wheel should work over the scrollbar");
    }
}

#[gpui::test]
fn horizontal_pdf_scrollbar_drags_from_the_bottom_edge(cx: &mut TestAppContext) {
    let mut r = open_reader_rig(cx, "reader-scrollbar-horizontal", "horizontal");
    let pane = r.pane_bounds();
    let grab = point(pane.left() + px(10.), pane.bottom() - px(7.));
    let end = point(pane.right() - px(1.), grab.y);
    r.cx.simulate_mouse_down(grab, MouseButton::Left, Modifiers::default());
    r.settle();
    r.cx.simulate_mouse_move(end, Some(MouseButton::Left), Modifiers::default());
    r.cx.simulate_mouse_up(end, MouseButton::Left, Modifiers::default());
    r.settle();
    assert!(r.cx.read(|cx| r.reader.read(cx).current_page_for_test()) > 0);
}
#[test]
fn legacy_saved_right_panel_tabs_map_to_merged_sidebar_tabs() {
    for (saved_id, expected_tab) in [
        ("references", SidebarTab::References),
        ("cited-by", SidebarTab::CitedBy),
        ("figures", SidebarTab::Figures),
        ("info", SidebarTab::Info),
    ] {
        let json = format!(
            r#"{{"sidebar_open": false, "right_panel_open": true, "right_panel_tab": "{saved_id}"}}"#
        );
        let session: ReaderSession = serde_json::from_str(&json).expect("parse legacy session");
        let (open, mapped_id) = session.resolved_sidebar_state();
        assert!(open, "legacy open right panel should open the left sidebar");
        assert_eq!(SidebarTab::from_id(mapped_id), Some(expected_tab));
    }
}
