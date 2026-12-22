//! Plugin UI host toasts enter AppState and follow the existing notification surface.


use gpui::{AppContext as _, TestAppContext};
use serde_json::json;
use zn_ui_state::backend::plugin_host_ui::dispatch_test_ui_import;
use zn_ui_state::AppState;
use zn_test_fixtures::{EnvIsolationGuard, TempLibraryFixture};

#[gpui::test]
fn plugin_toast_imports_show_update_and_close_in_app_state(cx: &mut TestAppContext) {
    let fixture = TempLibraryFixture::empty("plugin-host-ui-toast").expect("empty fixture");
    let _env = EnvIsolationGuard::enter(Some(&fixture));
    let app_state = AppState::open(Some(fixture.db_path_str().unwrap().to_owned()), false)
        .expect("open library");
    let state = cx.update(|cx| cx.new(|_| app_state));
    let host = state
        .read_with(cx, |st, _| st.plugin_ui_host())
        .expect("plugin UI host");

    let first = json!({
        "title": { "tag": "plain", "val": "Plugin saved" },
        "lines": [],
        "tone": "success",
        "durationMs": 5000,
        "actions": []
    });
    let instance = dispatch_test_ui_import(&host, "test@zinc.example", "show-toast", &[first])
        .expect("show-toast import succeeds")
        .expect("show-toast is handled");
    state.update(cx, |st, cx| {
        assert!(st.take_plugin_ui_actions(cx).is_empty());
        assert_eq!(
            st.visible_toasts().last().map(|toast| toast.title.as_str()),
            Some("Plugin saved")
        );
    });

    let updated = json!({
        "title": { "tag": "plain", "val": "Plugin saved twice" },
        "lines": [],
        "tone": "success",
        "durationMs": 5000,
        "actions": []
    });
    dispatch_test_ui_import(
        &host,
        "test@zinc.example",
        "update-toast",
        &[instance.clone(), updated],
    )
    .expect("update-toast import succeeds");
    state.update(cx, |st, cx| {
        st.take_plugin_ui_actions(cx);
        assert_eq!(
            st.visible_toasts().last().map(|toast| toast.title.as_str()),
            Some("Plugin saved twice")
        );
    });

    dispatch_test_ui_import(&host, "test@zinc.example", "close-toast", &[instance])
        .expect("close-toast import succeeds");
    state.update(cx, |st, cx| {
        st.take_plugin_ui_actions(cx);
        assert!(st.visible_toasts().is_empty());
    });
}
