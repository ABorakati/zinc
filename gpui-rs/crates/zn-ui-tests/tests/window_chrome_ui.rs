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
use zn_ui_state::{AppState, PersistedPrefs};
use zn_test_fixtures::{EnvIsolationGuard, TempLibraryFixture};
use zn_ui_theme::window_chrome::resize_edges;
use zn_ui_theme::{
    CloseWindow, MACOS_TRAFFIC_LIGHTS_INSET_PX, TopChromePlatform, WIN_CAPTION_BTN_W_PX,
    client_decorations,
};

const WINDOW_W: f32 = 1280.0;
const WINDOW_H: f32 = 800.0;

struct AppRig<'a> {
    cx: &'a mut VisualTestContext,
    app: Entity<ZincApp>,
    state: Entity<AppState>,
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
    let app_state_for_view = state.clone();
    let (app, vcx) = cx.add_window_view(move |_, cx| ZincApp::new(app_state_for_view, cx));
    vcx.simulate_resize(size(px(WINDOW_W), px(WINDOW_H)));
    let window = vcx.update(|window, _| window.window_handle());
    let mut rig = AppRig {
        cx: vcx,
        app,
        state,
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

    // "Close Window" in the menu bar runs the same checks.
    r.cx.update(|window, cx| {
        zn_gpui_app::desktop::register_window_menu_actions(cx);
        window.activate_window();
    });
    r.focus_app();
    r.cx.dispatch_action(zn_gpui_app::desktop::CloseActiveWindow);
    assert_eq!(calls.load(Ordering::SeqCst), 3);
    assert_eq!(r.cx.windows().len(), 1);

    // 3. Flipping allow=true lets CloseWindow remove the window after running close_request.
    allow.store(true, Ordering::SeqCst);
    r.focus_app();
    r.cx.simulate_click(close_bounds.center(), Modifiers::default());
    assert_eq!(calls.load(Ordering::SeqCst), 4);
    assert!(
        r.cx.windows().is_empty(),
        "window must be removed once close_request returns true"
    );
}

#[cfg(not(target_os = "macos"))]
#[gpui::test]
fn hide_app_minimizes_every_main_window_and_marks_tray_only_when_active(cx: &mut TestAppContext) {
    let fixture1 = TempLibraryFixture::empty("window-chrome-hide-1").expect("temp fixture 1");
    let _env = EnvIsolationGuard::enter(Some(&fixture1));
    let app_state1 = AppState::open(Some(fixture1.db_path_str().unwrap().to_owned()), false)
        .expect("open temp library 1");
    cx.update(|cx| cx.set_global(app_state1.build_theme_tokens()));
    let state1 = cx.update(|cx| cx.new(|_| app_state1));
    let s1 = state1.clone();
    let _w1 = cx
        .open_window(size(px(WINDOW_W), px(WINDOW_H)), move |_, cx| {
            cx.new(|cx| ZincApp::new(s1, cx))
        })
        .expect("open first main window");

    let fixture2 = TempLibraryFixture::empty("window-chrome-hide-2").expect("temp fixture 2");
    let app_state2 = AppState::open(Some(fixture2.db_path_str().unwrap().to_owned()), false)
        .expect("open temp library 2");
    let state2 = cx.update(|cx| cx.new(|_| app_state2));
    let s2 = state2.clone();
    let _w2 = cx
        .open_window(size(px(WINDOW_W), px(WINDOW_H)), move |_, cx| {
            cx.new(|cx| ZincApp::new(s2, cx))
        })
        .expect("open second main window");

    let minimized = Arc::new(AtomicUsize::new(0));
    cx.update(|cx| {
        let m = Arc::clone(&minimized);
        zn_gpui_app::desktop::hide_all_main_windows_with(
            cx,
            |_| false,
            move |_| {
                m.fetch_add(1, Ordering::SeqCst);
            },
        );
    });
    assert_eq!(minimized.load(Ordering::SeqCst), 2);
    assert_eq!(cx.windows().len(), 2, "windows must stay restorable");
    assert!(!cx.read(|cx| state1.read(cx).main_window_in_tray()));
    assert!(!cx.read(|cx| state2.read(cx).main_window_in_tray()));

    minimized.store(0, Ordering::SeqCst);
    cx.update(|cx| {
        let m = Arc::clone(&minimized);
        zn_gpui_app::desktop::hide_all_main_windows_with(
            cx,
            |_| true,
            move |_| {
                m.fetch_add(1, Ordering::SeqCst);
            },
        );
    });
    assert_eq!(minimized.load(Ordering::SeqCst), 2);
    assert_eq!(cx.windows().len(), 2, "windows must stay restorable");
    assert!(cx.read(|cx| state1.read(cx).main_window_in_tray()));
    assert!(cx.read(|cx| state2.read(cx).main_window_in_tray()));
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

#[gpui::test]
fn cross_platform_top_chrome_renders_windows_flush_controls_macos_traffic_inset_and_menubar_pinning(
    cx: &mut TestAppContext,
) {
    let mut r = open_app_rig(cx, "window-chrome-cross-platform");

    // 1. Windows with menubar hidden: flush 46x40 caption buttons at top-right, no macOS spacer.
    r.state.update(r.cx, |s, cx| {
        s.show_menubar = false;
        s.top_chrome_override = Some(TopChromePlatform::Windows);
        cx.notify();
    });
    r.draw_frame();

    for sel in [
        "window-minimize",
        "window-maximize",
        "window-close",
        "topbar-drag-area",
    ] {
        assert!(
            r.cx.debug_bounds(sel).is_some(),
            "`{sel}` should render under TopChromePlatform::Windows"
        );
    }
    assert!(
        r.cx.debug_bounds("topbar-macos-traffic-spacer").is_none(),
        "macOS traffic-light spacer must not render on Windows"
    );
    let close_b = r
        .cx
        .debug_bounds("window-close")
        .expect("window-close bounds on Windows");
    assert!(
        (f32::from(close_b.right()) - WINDOW_W).abs() <= 1.0,
        "window-close right edge should be flush with window edge, got {}",
        f32::from(close_b.right())
    );
    assert!(
        f32::from(close_b.top()).abs() <= 1.0,
        "window-close top edge should be flush with window top, got {}",
        f32::from(close_b.top())
    );
    assert!(
        (f32::from(close_b.size.width) - WIN_CAPTION_BTN_W_PX).abs() <= 1.0,
        "window-close width should be {WIN_CAPTION_BTN_W_PX}, got {}",
        f32::from(close_b.size.width)
    );
    assert!(
        (f32::from(close_b.size.height) - 40.0).abs() <= 1.0,
        "window-close height should be 40.0 when menubar is hidden, got {}",
        f32::from(close_b.size.height)
    );

    // 2. Windows with menubar shown: caption buttons move up into the 28px menubar row at top-right.
    r.state.update(r.cx, |s, cx| {
        s.show_menubar = true;
        s.top_chrome_override = Some(TopChromePlatform::Windows);
        cx.notify();
    });
    r.draw_frame();

    assert!(
        r.cx.debug_bounds("topbar-menubar").is_some(),
        "topbar-menubar should render when show_menubar is true"
    );
    let close_b = r
        .cx
        .debug_bounds("window-close")
        .expect("window-close bounds on Windows with menubar");
    assert!(
        (f32::from(close_b.right()) - WINDOW_W).abs() <= 1.0,
        "window-close right edge should remain flush with menubar shown, got {}",
        f32::from(close_b.right())
    );
    assert!(
        f32::from(close_b.top()).abs() <= 1.0,
        "window-close top edge should remain flush at y=0 in menubar, got {}",
        f32::from(close_b.top())
    );
    assert!(
        (f32::from(close_b.size.height) - 28.0).abs() <= 1.0,
        "window-close height should match 28px menubar, got {}",
        f32::from(close_b.size.height)
    );

    // 3. macOS with menubar hidden: 74px left traffic-light spacer at x=0, no right-hand buttons.
    r.state.update(r.cx, |s, cx| {
        s.show_menubar = false;
        s.top_chrome_override = Some(TopChromePlatform::MacOs);
        cx.notify();
    });
    r.draw_frame();

    let spacer_b = r
        .cx
        .debug_bounds("topbar-macos-traffic-spacer")
        .expect("topbar-macos-traffic-spacer should render on macOS");
    let left_toggle_b = r
        .cx
        .debug_bounds("topbar-left-toggle")
        .expect("topbar-left-toggle should render on macOS");
    assert!(
        f32::from(spacer_b.origin.x).abs() <= 1.0,
        "macOS traffic-light spacer should start at x=0, got {}",
        f32::from(spacer_b.origin.x)
    );
    assert!(
        (f32::from(spacer_b.size.width) - MACOS_TRAFFIC_LIGHTS_INSET_PX).abs() <= 1.0,
        "macOS traffic-light spacer width should be {MACOS_TRAFFIC_LIGHTS_INSET_PX}, got {}",
        f32::from(spacer_b.size.width)
    );
    assert!(
        spacer_b.right() <= left_toggle_b.left() + px(1.0),
        "macOS traffic-light spacer ({:?}) should sit to the left of topbar-left-toggle ({:?})",
        spacer_b,
        left_toggle_b
    );
    assert!(
        r.cx.debug_bounds("topbar-drag-area").is_some(),
        "topbar-drag-area should render on macOS"
    );
    for sel in ["window-minimize", "window-maximize", "window-close"] {
        assert!(
            r.cx.debug_bounds(sel).is_none(),
            "`{sel}` must not render on macOS (AppKit owns the traffic lights)"
        );
    }

    // 4. Linux client decorations with menubar shown: window buttons sit on row 1 (topbar-menubar).
    r.state.update(r.cx, |s, cx| {
        s.show_menubar = true;
        s.top_chrome_override = Some(TopChromePlatform::LinuxClient);
        cx.notify();
    });
    r.draw_frame();

    for sel in ["window-minimize", "window-maximize", "window-close"] {
        assert!(
            r.cx.debug_bounds(sel).is_some(),
            "`{sel}` should render under TopChromePlatform::LinuxClient with menubar"
        );
    }
    let close_b = r
        .cx
        .debug_bounds("window-close")
        .expect("window-close bounds on LinuxClient with menubar");
    assert!(
        f32::from(close_b.top()) < 28.0,
        "window-close should sit on topbar-menubar (top < 28), got {}",
        f32::from(close_b.top())
    );
}

#[gpui::test]
fn settings_general_exposes_and_persists_themed_window_titlebar_toggle(cx: &mut TestAppContext) {
    let mut r = open_app_rig(cx, "window-chrome-settings-titlebar");
    assert!(
        r.state.read_with(r.cx, |s, _| s.custom_titlebar),
        "custom_titlebar should default to true"
    );

    r.cx.simulate_resize(size(px(WINDOW_W), px(1200.0)));
    r.state.update(r.cx, |s, cx| {
        s.open_settings(Some("general"), cx);
    });
    r.draw_frame();

    let toggle_b = r
        .cx
        .debug_bounds("settings-general-custom-titlebar")
        .expect("settings-general-custom-titlebar should render in Settings > General");
    r.cx.simulate_click(toggle_b.center(), Modifiers::default());
    r.cx.run_until_parked();
    r.draw_frame();

    assert!(
        !r.state.read_with(r.cx, |s, _| s.custom_titlebar),
        "clicking settings-general-custom-titlebar should set custom_titlebar to false"
    );
    let prefs_file = zn_ui_state::backend::prefs_path().expect("isolated prefs path");
    let saved: PersistedPrefs = serde_json::from_str(
        &std::fs::read_to_string(&prefs_file).expect("read saved prefs.json"),
    )
    .expect("parse saved prefs.json");
    assert!(
        !saved.custom_titlebar,
        "custom_titlebar = false should be persisted to prefs.json"
    );

    let toggle_b = r
        .cx
        .debug_bounds("settings-general-custom-titlebar")
        .expect("settings-general-custom-titlebar should remain rendered after toggle");
    r.cx.simulate_click(toggle_b.center(), Modifiers::default());
    r.cx.run_until_parked();
    r.draw_frame();

    assert!(
        r.state.read_with(r.cx, |s, _| s.custom_titlebar),
        "clicking settings-general-custom-titlebar again should restore custom_titlebar to true"
    );
    let saved: PersistedPrefs = serde_json::from_str(
        &std::fs::read_to_string(&prefs_file).expect("read saved prefs.json"),
    )
    .expect("parse saved prefs.json");
    assert!(
        saved.custom_titlebar,
        "restored custom_titlebar = true should be persisted to prefs.json"
    );
}

#[gpui::test]
fn a_main_window_counts_as_open_while_it_is_still_opening(cx: &mut TestAppContext) {
    let r = open_app_rig(cx, "window-chrome-opening-window-counts");
    r.cx.update(|_, cx| {
        let theme = cx.global::<zn_ui_theme::ThemeTokens>().clone();
        zn_gpui_app::open_secondary_main_window(
            Some(":memory:".to_owned()),
            true,
            theme,
            cx,
            |opened, _| {
                opened.expect("second window");
            },
        )
        .expect("library for the second window")
        .detach();
        assert_eq!(cx.windows().len(), 1, "not there yet");
        assert_eq!(zn_gpui_app::open_main_window_count(cx), 2);
    });
    r.cx.run_until_parked();
    r.cx.update(|_, cx| {
        assert_eq!(cx.windows().len(), 2);
        assert_eq!(zn_gpui_app::open_main_window_count(cx), 2);
    });
}

#[gpui::test]
fn status_bar_says_that_citations_are_not_updated_and_leads_to_the_reason(cx: &mut TestAppContext) {
    let mut r = open_app_rig(cx, "window-chrome-status-bar-citations-stopped");
    assert!(r.cx.debug_bounds("status-citations-stopped").is_none());
    r.state.update(r.cx, |st, cx| {
        st.cite_watch_status.stopped = Some("no room for more copies".into());
        cx.notify();
    });
    r.cx.run_until_parked();
    r.draw_frame();
    let pill = r.cx.debug_bounds("status-citations-stopped").expect("shown in the main window");
    r.cx.simulate_click(pill.center(), gpui::Modifiers::default());
    r.cx.run_until_parked();
    r.draw_frame();
    assert!(r.cx.debug_bounds("doc-scanner-dialog").is_some());
}

#[gpui::test]
fn status_bar_keeps_single_connected_indicator_and_hides_steady_sync_pill(cx: &mut TestAppContext) {
    let mut r = open_app_rig(cx, "window-chrome-status-bar-single-connected");

    // 1. Initial SyncState::Idle shows only the single connector pill and no sync pill.
    assert!(
        matches!(
            r.state.read_with(r.cx, |st, _| st.sync_status.clone()),
            zn_ui_state::SyncState::Idle
        ),
        "initial sync_status should be SyncState::Idle"
    );
    assert!(
        r.cx.debug_bounds("status-connector-pill").is_some(),
        "status-connector-pill should render on initial SyncState::Idle"
    );
    assert!(
        r.cx.debug_bounds("status-sync-pill").is_none(),
        "status-sync-pill must be hidden on initial SyncState::Idle"
    );

    // 2. Steady connected SyncState::Synced("Connected as ...") must not add a second pill.
    r.state.update(r.cx, |st, cx| {
        st.sync_status =
            zn_ui_state::SyncState::Synced("Connected as alice (user 1234567)".into());
        cx.notify();
    });
    r.cx.run_until_parked();
    r.draw_frame();
    assert!(
        r.cx.debug_bounds("status-connector-pill").is_some(),
        "status-connector-pill should remain visible when SyncState::Synced"
    );
    assert!(
        r.cx.debug_bounds("status-sync-pill").is_none(),
        "status-sync-pill must stay hidden when SyncState::Synced (no duplicate connected pill)"
    );

    // 3. Active SyncState::Syncing shows the transient sync pill.
    r.state.update(r.cx, |st, cx| {
        st.sync_status = zn_ui_state::SyncState::Syncing;
        cx.notify();
    });
    r.cx.run_until_parked();
    r.draw_frame();
    assert!(
        r.cx.debug_bounds("status-sync-pill").is_some(),
        "status-sync-pill should appear during SyncState::Syncing"
    );

    // 4. Returning to steady SyncState::Synced hides the sync pill again.
    r.state.update(r.cx, |st, cx| {
        st.sync_status =
            zn_ui_state::SyncState::Synced("Connected as alice (user 1234567)".into());
        cx.notify();
    });
    r.cx.run_until_parked();
    r.draw_frame();
    assert!(
        r.cx.debug_bounds("status-connector-pill").is_some(),
        "status-connector-pill should remain visible after sync completes"
    );
    assert!(
        r.cx.debug_bounds("status-sync-pill").is_none(),
        "status-sync-pill must disappear once SyncState::Synced resumes"
    );
}
