//! The sidebar, the item list and the item pane keep their last drawing until they are notified,
//! so a change in one does not draw the others again. These tests mount a whole `ZincApp` and
//! check that a pane is still drawn again for everything it shows.

use gpui::{AppContext as _, Entity, TestAppContext, VisualTestContext, px, size};
use zn_gpui_app::ZincApp;
use zn_test_fixtures::{EnvIsolationGuard, TempLibraryFixture};
use zn_ui_state::AppState;

struct Rig<'a> {
    cx: &'a mut VisualTestContext,
    app: Entity<ZincApp>,
    state: Entity<AppState>,
    _fixture: TempLibraryFixture,
    _env: EnvIsolationGuard,
}

fn rig<'a>(cx: &'a mut TestAppContext, label: &str) -> Rig<'a> {
    let fixture = TempLibraryFixture::seeded(label).expect("fixture");
    let env = EnvIsolationGuard::enter(Some(&fixture));
    let mut app_state =
        AppState::open(Some(fixture.db_path_str().unwrap().to_owned()), false).expect("open");
    app_state.suppress_startup_connector_prompt();
    cx.update(|cx| cx.set_global(app_state.build_theme_tokens()));
    let state = cx.update(|cx| cx.new(|_| app_state));
    let st = state.clone();
    let (app, vcx) = cx.add_window_view(move |_, cx| ZincApp::new(st, cx));
    vcx.simulate_resize(size(px(1400.), px(900.)));
    vcx.run_until_parked();
    Rig { cx: vcx, app, state, _fixture: fixture, _env: env }
}

impl Rig<'_> {
    /// A new frame in which no pane was notified.
    fn draw_the_app_again(&mut self) {
        self.app.update(self.cx, |_, cx| cx.notify());
        self.cx.run_until_parked();
    }

    fn banner_is_drawn(&mut self) -> bool {
        self.cx.debug_bounds("storage-quota-banner").is_some()
    }
}

#[gpui::test]
fn a_pane_is_drawn_again_only_when_what_it_shows_changes(cx: &mut TestAppContext) {
    let mut r = rig(cx, "pane-drawing");
    assert!(!r.banner_is_drawn());

    // Changed behind the list's back: another view's redraw leaves the list as it was.
    r.state.update(r.cx, |st, _| st.storage_quota_exceeded = Some("Storage is full".into()));
    r.draw_the_app_again();
    assert!(!r.banner_is_drawn(), "the item list was drawn again without being notified");

    // The state tells its observers, and the list notices the banner.
    r.state.update(r.cx, |_, cx| cx.notify());
    r.cx.run_until_parked();
    assert!(r.banner_is_drawn(), "the item list did not notice the storage banner");
}

/// GPUI builds the accessibility tree from what is drawn in a frame, so a pane that kept its
/// drawing would vanish from screen readers.
#[gpui::test]
fn screen_readers_keep_every_pane(cx: &mut TestAppContext) {
    let mut r = rig(cx, "pane-a11y");
    r.cx.simulate_accessibility_activation();
    r.cx.run_until_parked();
    for frame in 0..3 {
        r.draw_the_app_again();
        let tree = r
            .cx
            .update(|window, _| window.debug_a11y_tree_json())
            .expect("the tree is recorded");
        assert!(tree.contains("Item list"), "frame {frame}: the item list is missing");
    }
}
