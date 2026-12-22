//! Opening a saved web page must build the embedded browser view OUTSIDE GPUI's paint pass.
//!
//! On Windows, creating the WebView2 child runs a nested message loop. If that happens while GPUI
//! holds its App borrow (as it does during paint), window messages re-enter GPUI, hit the borrow,
//! panic inside the window procedure and abort the whole app. A real WebView2 cannot be built
//! headlessly, so this test replaces the creation step with a hook and checks the scheduling:
//! the hook is not called during paint, runs once afterwards with GPUI free to re-enter, and the
//! tab then becomes ready.

use std::cell::Cell;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::rc::Rc;

use gpui::{AppContext as _, IntoElement, TestAppContext, point, px, size};
use zn_ui_state::AppState;
use zn_test_fixtures::{EnvIsolationGuard, TempLibraryFixture};
use zn_ui_webview::host::CreateHook;
use zn_ui_webview::{WebTabKind, WebTabView};

#[gpui::test]
fn opening_a_web_tab_builds_the_view_outside_the_paint_pass(cx: &mut TestAppContext) {
    let fixture = TempLibraryFixture::seeded("webview-open").expect("fixture");
    let _env = EnvIsolationGuard::enter(Some(&fixture));
    let app_state =
        AppState::open(Some(fixture.db_path_str().unwrap().to_owned()), false).expect("open");
    cx.update(|cx| cx.set_global(app_state.build_theme_tokens()));
    let state = cx.update(|cx| cx.new(|_| app_state));

    let calls = Rc::new(Cell::new(0usize));
    // Whether GPUI could be re-entered from inside the creation step.
    let reentered_ok = Rc::new(Cell::new(None::<bool>));
    let async_cx = cx.to_async();
    let hook: CreateHook = {
        let calls = Rc::clone(&calls);
        let reentered_ok = Rc::clone(&reentered_ok);
        Rc::new(move |_tab_id: &str, _url: &str| {
            calls.set(calls.get() + 1);
            // This is what a nested message loop does: touch GPUI state. It panics with a
            // RefCell borrow error if the App is still borrowed by the caller.
            let probe = async_cx.clone();
            let ok = catch_unwind(AssertUnwindSafe(|| probe.update(|_app| ()))).is_ok();
            reentered_ok.set(Some(ok));
            Ok(())
        })
    };

    let st = state.clone();
    // The window paints as soon as it opens, so the hook must be in place before that first
    // paint (installing it afterwards would let the first paint queue a real WebView2 build).
    let (view, vcx) = cx.add_window_view(move |_, cx| {
        let view = WebTabView::new(
            "web-tab-1".into(),
            WebTabKind::Snapshot {
                title: "Saved page".into(),
                file_path: None,
                url: Some("https://example.org/article".into()),
            },
            0,
            st,
            cx,
        );
        view.set_native_create_hook_for_test(hook);
        view
    });

    let draw = |vcx: &mut gpui::VisualTestContext, view: &gpui::Entity<WebTabView>| {
        let v = view.clone();
        vcx.draw(point(px(0.), px(0.)), size(px(900.), px(700.)), move |_, _| v.into_element());
    };

    // Painting only asks for the view. If the build ran inside the paint pass, the re-entry
    // probe below would record `Some(false)`.
    draw(vcx, &view);
    assert!(calls.get() <= 1, "painting asked for more than one native view");

    // Once GPUI is free again, the view is built exactly once and the tab becomes ready.
    vcx.run_until_parked();
    assert_eq!(calls.get(), 1, "the native view should be created exactly once");
    assert_eq!(
        reentered_ok.get(),
        Some(true),
        "GPUI was still borrowed while the native view was being created"
    );
    assert!(view.read_with(vcx, |v, _| v.native_view_ready_for_test()));

    // Painting again must not ask for a second view.
    draw(vcx, &view);
    vcx.run_until_parked();
    assert_eq!(calls.get(), 1, "painting again created the native view twice");
}
