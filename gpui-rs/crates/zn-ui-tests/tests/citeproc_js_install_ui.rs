//! Headless GPUI UI harness tests for Settings > Cite > Formatting mode optional `citeproc-js`
//! auto-install, hot-reload, and one-click removal.

use std::fs;

use gpui::{
    AppContext as _, Entity, IntoElement, Modifiers, TestAppContext, VisualTestContext, point, px,
    size,
};
use zn_cite_runtime::{CITEPROC_JS_FILENAME, CiteprocJsSource, user_vendor_dir};
use zn_ui_settings::SettingsView;
use zn_ui_state::{AppState, CiteEngine};
use zn_test_fixtures::{EnvIsolationGuard, TempLibraryFixture};
use zn_ui_theme::bind_text_input_keys;

struct UnsetCiteprocEnvGuard {
    prev_worker: Option<String>,
    prev_js: Option<String>,
}

impl UnsetCiteprocEnvGuard {
    fn enter() -> Self {
        let prev_worker = std::env::var("ZN_CITEPROC_WORKER").ok();
        let prev_js = std::env::var("ZN_CITEPROC_JS").ok();
        // SAFETY: Called only while `EnvIsolationGuard` holds `GPUI_TEST_LOCK`.
        unsafe {
            std::env::remove_var("ZN_CITEPROC_WORKER");
            std::env::remove_var("ZN_CITEPROC_JS");
        }
        Self {
            prev_worker,
            prev_js,
        }
    }
}

impl Drop for UnsetCiteprocEnvGuard {
    fn drop(&mut self) {
        // SAFETY: Restored before `EnvIsolationGuard` releases `GPUI_TEST_LOCK`.
        unsafe {
            match &self.prev_worker {
                Some(v) => std::env::set_var("ZN_CITEPROC_WORKER", v),
                None => std::env::remove_var("ZN_CITEPROC_WORKER"),
            }
            match &self.prev_js {
                Some(v) => std::env::set_var("ZN_CITEPROC_JS", v),
                None => std::env::remove_var("ZN_CITEPROC_JS"),
            }
        }
    }
}

fn draw_view<V: gpui::Render + 'static>(
    vcx: &mut VisualTestContext,
    view: &Entity<V>,
    w: f32,
    h: f32,
) {
    let v = view.clone();
    vcx.draw(point(px(0.), px(0.)), size(px(w), px(h)), move |_, _| {
        v.into_element()
    });
    vcx.run_until_parked();
}

#[gpui::test]
fn settings_cite_renders_citeproc_js_installer_hot_reloads_and_removes(cx: &mut TestAppContext) {
    let fixture = TempLibraryFixture::seeded("settings-citeproc-install").expect("seeded library");
    let _env = EnvIsolationGuard::enter(Some(&fixture));
    let _citeproc_env = UnsetCiteprocEnvGuard::enter();

    let app_state = AppState::open(Some(fixture.db_path_str().unwrap().to_owned()), false)
        .expect("open temp library");
    cx.update(|cx| {
        bind_text_input_keys(cx);
        cx.set_global(app_state.build_theme_tokens());
    });
    let state = cx.update(|cx| cx.new(|_| app_state));
    cx.run_until_parked();

    let st = state.clone();
    let (settings, vcx) = cx.add_window_view(move |_, cx| SettingsView::new(st, cx));
    state.update(vcx, |s, cx| s.open_settings(Some("cite"), cx));
    draw_view(vcx, &settings, 1024., 760.);

    // 1. Not installed yet: Download + Open Folder controls render; Remove does not.
    assert!(vcx.debug_bounds("settings-citeproc-js-panel").is_some());
    assert!(vcx.debug_bounds("settings-open-citeproc-js-dir").is_some());
    let initially_installed = vcx.read(|cx| state.read(cx).citeproc_js_status().installed);
    if !initially_installed {
        assert!(vcx.debug_bounds("settings-download-citeproc-js").is_some());
        assert!(vcx.debug_bounds("settings-remove-citeproc-js").is_none());
    }

    // 2. Simulate installing user-managed citeproc-js worker into <ZN_DATA_DIR>/vendor/
    //    and hot-reloading CiteRuntime (no restart).
    let vendor_dir = user_vendor_dir();
    fs::create_dir_all(&vendor_dir).expect("create isolated vendor dir");
    let user_js = vendor_dir.join(CITEPROC_JS_FILENAME);
    fs::write(
        &user_js,
        b"// test citeproc-js\nvar CSL = {}; CSL.Engine = function() {};\n",
    )
    .expect("write synthetic citeproc-js worker");

    state.update(vcx, |s, cx| {
        s.refresh_citeproc_js_runtime(cx);
        s.set_cite_engine(CiteEngine::Citeproc, cx);
    });
    draw_view(vcx, &settings, 1024., 760.);

    vcx.read(|cx| {
        let s = state.read(cx);
        let status = s.citeproc_js_status();
        assert!(status.installed);
        assert!(status.is_user_managed);
        assert_eq!(status.source, CiteprocJsSource::UserVendor);
        assert!(s.service_status.citeproc_ready);
        assert_eq!(s.cite_engine, CiteEngine::Citeproc);
    });
    assert!(vcx.debug_bounds("settings-remove-citeproc-js").is_some());
    assert!(vcx.debug_bounds("settings-download-citeproc-js").is_none());

    // 3. Click Remove in the real Settings UI: deletes file, hot-reloads runtime, reverts engine.
    let remove_bounds = vcx
        .debug_bounds("settings-remove-citeproc-js")
        .expect("Remove button should be visible");
    vcx.simulate_click(remove_bounds.center(), Modifiers::default());
    vcx.run_until_parked();
    draw_view(vcx, &settings, 1024., 760.);

    assert!(
        !user_js.exists(),
        "clicking Remove should delete user-managed citeproc-js worker"
    );
    vcx.read(|cx| {
        let s = state.read(cx);
        if !s.citeproc_js_status().installed {
            assert_eq!(
                s.cite_engine,
                CiteEngine::CiteprocRs,
                "removing active citeproc-js should revert to built-in citeproc-rs"
            );
            assert!(!s.service_status.citeproc_ready);
        }
    });
}
