//! Toast lifetime, the capped on-screen stack, and the notification tray behind the status bar bell.
//!
//! Every test opens an isolated throwaway library (`TempLibraryFixture`) and never touches
//! `data/library.sqlite`.

use std::time::Duration;

use gpui::{
    AppContext as _, Entity, IntoElement, TestAppContext, VisualTestContext, point, px, size,
};
use zn_ui_chrome::OverlayHostView;
use zn_ui_state::{
    AppState, TOAST_AUTO_HIDE_SECS, TOAST_PROGRESS_AUTO_HIDE_SECS, ToastKind,
};
use zn_ui_tests::{EnvIsolationGuard, TempLibraryFixture};

struct Rig<'a> {
    cx: &'a mut VisualTestContext,
    state: Entity<AppState>,
    overlay: Entity<OverlayHostView>,
    _fixture: TempLibraryFixture,
    _env: EnvIsolationGuard,
}

fn open<'a>(cx: &'a mut TestAppContext, label: &str) -> Rig<'a> {
    let fixture = TempLibraryFixture::empty(label).expect("empty fixture");
    let env = EnvIsolationGuard::enter(Some(&fixture));
    let app_state = AppState::open(Some(fixture.db_path_str().unwrap().to_owned()), false)
        .expect("open library");
    cx.update(|cx| cx.set_global(app_state.build_theme_tokens()));
    let state = cx.update(|cx| cx.new(|_| app_state));
    let st = state.clone();
    let (overlay, vcx) = cx.add_window_view(move |_, cx| OverlayHostView::new(st, cx));
    Rig {
        cx: vcx,
        state,
        overlay,
        _fixture: fixture,
        _env: env,
    }
}

impl Rig<'_> {
    fn toast(&mut self, title: &str, kind: ToastKind) {
        let title = title.to_owned();
        self.state
            .update(self.cx, |st, cx| st.toast(title, None, kind, cx));
        self.pump();
    }

    /// Run the ready tasks: the auto-hide timer is created when its task is first polled.
    fn pump(&mut self) {
        self.cx.run_until_parked();
    }

    fn tick(&mut self, ms: u64) {
        self.cx.executor().advance_clock(Duration::from_millis(ms));
        self.cx.run_until_parked();
    }

    fn drawn(&self) -> Vec<String> {
        self.cx.read(|cx| {
            let st = self.state.read(cx);
            st.visible_toasts()
                .iter()
                .map(|t| t.title.clone())
                .collect()
        })
    }

    fn on_screen(&self) -> usize {
        self.cx.read(|cx| self.state.read(cx).toasts.len())
    }

    fn tray(&self) -> Vec<(String, ToastKind)> {
        self.cx.read(|cx| {
            let st = self.state.read(cx);
            st.notifications
                .iter()
                .map(|n| (n.title.clone(), n.kind))
                .collect()
        })
    }

    fn unread(&self) -> usize {
        self.cx.read(|cx| self.state.read(cx).unread_notifications)
    }

    fn draw(&mut self) {
        let overlay = self.overlay.clone();
        self.cx.draw(
            point(px(0.), px(0.)),
            size(px(1100.), px(760.)),
            move |_, _| overlay.into_element(),
        );
        // The window's own frame promotes the selectors into `rendered_frame`.
        self.cx.run_until_parked();
    }
}

#[gpui::test]
fn ordinary_toasts_expire_without_entering_the_tray(cx: &mut TestAppContext) {
    let mut r = open(cx, "notifications-transient");
    r.toast("Saved search updated", ToastKind::Info);
    r.toast("Could not open the PDF", ToastKind::Error);
    assert_eq!(r.drawn().len(), 2);
    assert!(r.tray().is_empty());
    assert_eq!(r.unread(), 0);
    r.tick(TOAST_AUTO_HIDE_SECS * 1000 + 100);
    assert_eq!(r.drawn(), ["Could not open the PDF"]);
    r.tick(TOAST_AUTO_HIDE_SECS * 1000 + 100);
    assert!(r.drawn().is_empty());
    assert!(r.tray().is_empty());
}

#[gpui::test]
fn updates_remain_until_dismissed_and_count_as_unread(cx: &mut TestAppContext) {
    let mut r = open(cx, "notifications-update");
    r.toast("Ordinary", ToastKind::Info);
    r.state.update(r.cx, |st, cx| {
        st.update_notification("Update available", None, ToastKind::Info, cx);
    });
    r.pump();
    assert_eq!(r.unread(), 1);
    r.tick(TOAST_AUTO_HIDE_SECS * 1000 + 100);
    assert_eq!(r.tray(), [("Update available".to_owned(), ToastKind::Info)]);
    r.state.update(r.cx, |st, cx| st.open_notification_tray(cx));
    assert_eq!(r.unread(), 0);
    let id = r.cx.read(|cx| r.state.read(cx).notifications[0].id);
    r.state.update(r.cx, |st, cx| st.dismiss_notification(id, cx));
    assert!(r.tray().is_empty());
}

#[gpui::test]
fn running_job_stays_until_finished_then_summary_is_transient(cx: &mut TestAppContext) {
    let mut r = open(cx, "notifications-progress");
    let id = r.state.update(r.cx, |st, cx| {
        st.upsert_toast(None, "Looking for PDFs", Some("0 of 2".into()), ToastKind::Info, cx)
    });
    r.pump();
    r.tick(TOAST_PROGRESS_AUTO_HIDE_SECS * 1000 + 100);
    assert!(r.drawn().is_empty());
    assert_eq!(r.tray().len(), 1);
    assert_eq!(r.unread(), 1);
    let updated_id = r.state.update(r.cx, |st, cx| {
        st.upsert_toast(Some(id), "Looking for PDFs", Some("1 of 2".into()), ToastKind::Info, cx)
    });
    assert_eq!(id, updated_id);
    assert_eq!(r.tray().len(), 1);
    r.state.update(r.cx, |st, cx| {
        st.dismiss_notification(id, cx);
        st.toast("Found PDFs", None, ToastKind::Success, cx);
    });
    r.pump();
    assert!(r.tray().is_empty());
    assert_eq!(r.unread(), 0);
    assert_eq!(r.drawn(), ["Found PDFs"]);
    r.tick(TOAST_AUTO_HIDE_SECS * 1000 + 100);
    assert!(r.drawn().is_empty());
}
