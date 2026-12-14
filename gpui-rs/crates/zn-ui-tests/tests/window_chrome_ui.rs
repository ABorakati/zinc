//! Headless GPUI UI tests for client-side window decorations, resize edges, `CloseWindow`
//! lifecycle, and standalone citation dialog chrome (Issue #25 / PR #26).

use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use gpui::{
    AnyWindowHandle, AppContext as _, Decorations, Entity, Focusable, Modifiers, MouseButton,
    ResizeEdge, TestAppContext, Tiling, VisualTestContext, point, px, size,
};
use zn_gpui_app::{CloseRequest, ZincApp};
use zn_ui_chrome::IntegrationDialogView;
use zn_ui_state::AppState;
use zn_ui_tests::{EnvIsolationGuard, TempLibraryFixture};
use zn_ui_theme::window_chrome::resize_edges;
use zn_ui_theme::{CloseWindow, client_decorations};

const WINDOW_W: f32 = 1280.0;
const WINDOW_H: f32 = 800.0;

struct AppRig<'a> {
    cx: &'a mut VisualTestContext,
    app: Entity<ZincApp>,
    window: AnyWindowHandle,
    _fixture: TempLibraryFixture,
    _env: EnvIsolationGuard,
}

fn open_app_rig<'a>(cx: &'a mut TestAppContext, label: &str) -> AppRig<'a> {
    let fixture = TempLibraryFixture::empty(label).expect("temp library fixture");
    let env = EnvIsolationGuard::enter(Some(&fixture));
    let app_state = AppState::open(Some(fixture.db_path_str().unwrap().to_owned()), false)
        .expect("open temp library");
    cx.update(|cx| cx.set_global(app_state.build_theme_tokens()));
    let state = cx.update(|cx| cx.new(|_| app_state));
    let (app, vcx) = cx.add_window_view(move |_, cx| ZincApp::new(state, cx));
    vcx.simulate_resize(size(px(WINDOW_W), px(WINDOW_H)));
    let window = vcx.update(|window, _| window.window_handle());
    let mut rig = AppRig {
        cx: vcx,
        app,
        window,
        _fixture: fixture,
        _env: env,
    };
    rig.focus_app();
    rig.draw_frame();
    rig
}

impl AppRig<'_> {
    fn draw_frame(&mut self) {
        self.cx.update(|window, cx| {
            window.refresh();
            let clear = window.draw(cx);
            clear.clear(cx);
        });
        self.cx.run_until_parked();
    }

    fn focus_app(&mut self) {
        let app = self.app.clone();
        self.cx.update(|window, cx| {
            let handle = app.read(cx).focus_handle(cx);
            window.focus(&handle, cx);
        });
    }

    fn set_decorations(&mut self, decorations: Decorations) {
        self.cx
            .simulate_window_decorations_change(self.window, decorations);
        self.cx.run_until_parked();
        self.draw_frame();
    }
}

#[gpui::test]
fn client_decorations_show_window_buttons_drag_areas_and_resize_edges(cx: &mut TestAppContext) {
    let mut r = open_app_rig(cx, "window-chrome-csd");

    // 1. Under default Decorations::Server, Zinc must not render client window buttons.
    assert_eq!(
        r.cx.update(|window, _| client_decorations(window)),
        None,
        "default test window should use server decorations"
    );
    for sel in ["window-minimize", "window-maximize", "window-close"] {
        assert!(
            r.cx.debug_bounds(sel).is_none(),
            "`{sel}` must not be rendered under Decorations::Server"
        );
    }

    // 2. Under floating Decorations::Client, minimize/maximize/close buttons appear in order on
    //    the right of the top bar, and all 8 resize edges/corners are active.
    r.set_decorations(Decorations::Client {
        tiling: Tiling::default(),
    });
    let tiling =
        r.cx.update(|window, _| client_decorations(window))
            .expect("client_decorations must return Some under Decorations::Client");
    assert_eq!(
        resize_edges(tiling),
        vec![
            ResizeEdge::Top,
            ResizeEdge::Bottom,
            ResizeEdge::Left,
            ResizeEdge::Right,
            ResizeEdge::TopLeft,
            ResizeEdge::TopRight,
            ResizeEdge::BottomLeft,
            ResizeEdge::BottomRight,
        ]
    );

    let min_b =
        r.cx.debug_bounds("window-minimize")
            .expect("window-minimize should render under Decorations::Client");
    let max_b =
        r.cx.debug_bounds("window-maximize")
            .expect("window-maximize should render under Decorations::Client");
    let close_b =
        r.cx.debug_bounds("window-close")
            .expect("window-close should render under Decorations::Client");

    for (name, b) in [
        ("window-minimize", min_b),
        ("window-maximize", max_b),
        ("window-close", close_b),
    ] {
        assert!(
            f32::from(b.size.width) >= 20.0 && f32::from(b.size.height) >= 20.0,
            "`{name}` must have non-zero clickable bounds, got {:?}",
            b.size
        );
    }
    assert!(
        min_b.origin.x < max_b.origin.x && max_b.origin.x < close_b.origin.x,
        "window buttons should be ordered minimize -> maximize -> close from left to right"
    );

    // Pressing any free resize edge or corner hits the resize zone cleanly without panicking.
    for edge_pt in [
        point(px(2.0), px(WINDOW_H / 2.0)),
        point(px(WINDOW_W - 2.0), px(WINDOW_H / 2.0)),
        point(px(WINDOW_W / 2.0), px(2.0)),
        point(px(WINDOW_W / 2.0), px(WINDOW_H - 2.0)),
        point(px(3.0), px(3.0)),
        point(px(WINDOW_W - 3.0), px(WINDOW_H - 3.0)),
    ] {
        r.cx.simulate_mouse_down(edge_pt, MouseButton::Left, Modifiers::default());
        r.cx.simulate_mouse_up(edge_pt, MouseButton::Left, Modifiers::default());
    }

    // 3. Under tiled/maximized Decorations::Client, resize edges disappear while window buttons
    //    remain visible.
    r.set_decorations(Decorations::Client {
        tiling: Tiling::tiled(),
    });
    let tiled =
        r.cx.update(|window, _| client_decorations(window))
            .expect("client_decorations must still be Some when maximized/tiled");
    assert!(
        resize_edges(tiled).is_empty(),
        "maximized/tiled window must have no resize edges"
    );
    for sel in ["window-minimize", "window-maximize", "window-close"] {
        assert!(
            r.cx.debug_bounds(sel).is_some(),
            "`{sel}` must remain rendered when maximized/tiled under Decorations::Client"
        );
    }

    // 4. Returning to Decorations::Server hides the client window buttons again.
    r.set_decorations(Decorations::Server);
    assert_eq!(r.cx.update(|window, _| client_decorations(window)), None);
    for sel in ["window-minimize", "window-maximize", "window-close"] {
        assert!(
            r.cx.debug_bounds(sel).is_none(),
            "`{sel}` must disappear after returning to Decorations::Server"
        );
    }
}

#[gpui::test]
fn close_window_action_runs_close_request_before_removing_window(cx: &mut TestAppContext) {
    let mut r = open_app_rig(cx, "window-chrome-close-request");
    r.set_decorations(Decorations::Client {
        tiling: Tiling::default(),
    });

    let calls = Arc::new(AtomicUsize::new(0));
    let allow = Arc::new(AtomicBool::new(false));
    let close_req: CloseRequest = Rc::new({
        let calls = Arc::clone(&calls);
        let allow = Arc::clone(&allow);
        move |_window, _cx| {
            calls.fetch_add(1, Ordering::SeqCst);
            allow.load(Ordering::SeqCst)
        }
    });
    r.app.update(r.cx, |app, cx| {
        app.set_close_request(close_req);
        cx.notify();
    });
    r.draw_frame();

    // 1. Clicking the rendered client close button with allow=false runs close_request and keeps
    //    the window open.
    let close_bounds =
        r.cx.debug_bounds("window-close")
            .expect("window-close button must be rendered under Decorations::Client");
    r.focus_app();
    r.cx.simulate_click(close_bounds.center(), Modifiers::default());
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    assert_eq!(
        r.cx.windows().len(),
        1,
        "window must remain open when close_request returns false"
    );

    // 2. Dispatching CloseWindow directly while allow=false also runs close_request and stays open.
    r.focus_app();
    r.cx.dispatch_action(CloseWindow);
    assert_eq!(calls.load(Ordering::SeqCst), 2);
    assert_eq!(
        r.cx.windows().len(),
        1,
        "CloseWindow action must keep the window open when close_request returns false"
    );

    // 3. Flipping allow=true lets CloseWindow remove the window after running close_request.
    allow.store(true, Ordering::SeqCst);
    r.focus_app();
    r.cx.simulate_click(close_bounds.center(), Modifiers::default());
    assert_eq!(calls.load(Ordering::SeqCst), 3);
    assert!(
        r.cx.windows().is_empty(),
        "window must be removed once close_request returns true"
    );
}

#[gpui::test]
fn standalone_integration_dialog_uses_client_decorations_drag_and_resize(cx: &mut TestAppContext) {
    let fixture = TempLibraryFixture::empty("window-chrome-integration-dialog")
        .expect("temp library fixture");
    let _env = EnvIsolationGuard::enter(Some(&fixture));
    let app_state = AppState::open(Some(fixture.db_path_str().unwrap().to_owned()), false)
        .expect("open temp library");
    cx.update(|cx| cx.set_global(app_state.build_theme_tokens()));
    let state = cx.update(|cx| cx.new(|_| app_state));

    let (_dialog, vcx) =
        cx.add_window_view(move |_, cx| IntegrationDialogView::new(state, true, cx));
    vcx.simulate_resize(size(px(640.0), px(420.0)));
    let window = vcx.update(|window, _| window.window_handle());

    let draw_dialog = |vcx: &mut VisualTestContext| {
        vcx.update(|window, cx| {
            window.refresh();
            let clear = window.draw(cx);
            clear.clear(cx);
        });
        vcx.run_until_parked();
    };

    // 1. Default Decorations::Server renders cleanly with no client decorations active.
    draw_dialog(vcx);
    assert_eq!(vcx.update(|window, _| client_decorations(window)), None);

    // 2. Switching to floating Decorations::Client enables the top drag strip and resize frame.
    vcx.simulate_window_decorations_change(
        window,
        Decorations::Client {
            tiling: Tiling::default(),
        },
    );
    vcx.run_until_parked();
    draw_dialog(vcx);

    let tiling = vcx
        .update(|window, _| client_decorations(window))
        .expect("standalone integration dialog should detect Decorations::Client");
    assert_eq!(resize_edges(tiling).len(), 8);

    // Clicking the top drag strip (without dragging) and a resize edge executes cleanly.
    vcx.simulate_click(point(px(320.0), px(6.0)), Modifiers::default());
    vcx.simulate_mouse_down(
        point(px(2.0), px(200.0)),
        MouseButton::Left,
        Modifiers::default(),
    );
    vcx.simulate_mouse_up(
        point(px(2.0), px(200.0)),
        MouseButton::Left,
        Modifiers::default(),
    );
    draw_dialog(vcx);

    // 3. Tiled Decorations::Client drops resize edges and renders cleanly; returning to Server
    //    deactivates client decorations cleanly.
    vcx.simulate_window_decorations_change(
        window,
        Decorations::Client {
            tiling: Tiling::tiled(),
        },
    );
    vcx.run_until_parked();
    draw_dialog(vcx);
    assert!(
        resize_edges(
            vcx.update(|window, _| client_decorations(window))
                .expect("client decorations still active while tiled")
        )
        .is_empty()
    );

    vcx.simulate_window_decorations_change(window, Decorations::Server);
    vcx.run_until_parked();
    draw_dialog(vcx);
    assert_eq!(vcx.update(|window, _| client_decorations(window)), None);
}
