//! Toast lifetime, the capped on-screen stack, and the notification tray behind the status bar bell.
//!
//! Every test opens an isolated throwaway library (`TempLibraryFixture`) and never touches
//! `data/library.sqlite`.

use std::time::Duration;

use gpui::{
    AppContext as _, Entity, IntoElement as _, Modifiers, TestAppContext, VisualTestContext,
    point, px, size,
};
use zn_ui_chrome::OverlayHostView;
use zn_ui_state::{
    AppState, PendingUpdateNotificationAction, TOAST_AUTO_HIDE_SECS,
    TOAST_PROGRESS_AUTO_HIDE_SECS, TOAST_UPDATE_AUTO_HIDE_SECS, ToastKind,
    UpdateNotificationPhase,
};
use zn_test_fixtures::{EnvIsolationGuard, TempLibraryFixture};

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
    fn draw(&mut self, width: f32, height: f32) {
        self.cx.simulate_resize(size(px(width), px(height)));
        self.cx.run_until_parked();
        for _ in 0..2 {
            let v = self.overlay.clone();
            self.cx.draw(
                point(px(0.), px(0.)),
                size(px(width), px(height)),
                move |_, _| v.into_element(),
            );
            self.cx.run_until_parked();
        }
    }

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

#[gpui::test]
fn update_available_renders_actions_in_toast_and_tray(cx: &mut TestAppContext) {
    let mut r = open(cx, "notifications-update-available-actions");
    r.state.update(r.cx, |st, cx| {
        st.update_notification_with_phase(
            "Update available: Zinc 0.6.0",
            Some("Download now or review release notes in Settings.".into()),
            ToastKind::Info,
            Some(UpdateNotificationPhase::Available {
                version: "0.6.0".into(),
                manual_only: false,
            }),
            cx,
        );
    });
    r.draw(980.0, 720.0);

    let dl_bounds = r
        .cx
        .debug_bounds("update-notif-download")
        .expect("toast Download button");
    assert!(r.cx.debug_bounds("update-notif-details").is_some());
    assert!(r.cx.debug_bounds("update-notif-ignore").is_some());

    // Clicking Download records the pending action and does NOT dismiss the notification or toast.
    r.cx.simulate_click(dl_bounds.center(), Modifiers::default());
    r.draw(980.0, 720.0);
    assert_eq!(
        r.cx.read(|cx| r.state.read(cx).pending_update_action),
        Some(PendingUpdateNotificationAction::Download)
    );
    assert_eq!(r.tray().len(), 1);
    assert_eq!(r.drawn(), ["Update available: Zinc 0.6.0"]);

    // Open the notification tray and confirm tray action buttons render as well.
    r.state.update(r.cx, |st, cx| st.open_notification_tray(cx));
    r.draw(980.0, 720.0);
    assert!(r.cx.debug_bounds("tray-update-notif-download").is_some());
    assert!(r.cx.debug_bounds("tray-update-notif-ignore").is_some());
}

#[gpui::test]
fn update_ready_restart_and_ignore_for_now(cx: &mut TestAppContext) {
    let mut r = open(cx, "notifications-update-ready-ignore");
    r.state.update(r.cx, |st, cx| {
        st.update_notification_with_phase(
            "Update available: Zinc 0.6.0",
            Some("Downloading update…".into()),
            ToastKind::Info,
            Some(UpdateNotificationPhase::Downloading {
                version: "0.6.0".into(),
                received: 0,
                total: 100,
            }),
            cx,
        );
    });
    r.pump();
    assert_eq!(r.unread(), 1);

    // Progress updates mutate in place without bumping unread or adding duplicates.
    r.state.update(r.cx, |st, cx| {
        st.set_update_notification_progress("0.6.0", 45, 100, cx);
    });
    r.pump();
    assert_eq!(r.unread(), 1);
    assert_eq!(r.tray().len(), 1);
    assert_eq!(
        r.cx.read(|cx| r.state.read(cx).notifications[0].description.clone()),
        Some("Downloading update… 45%".into())
    );

    // Transition to ReadyToRestart replaces the update entry and shows Restart to Update.
    r.state.update(r.cx, |st, cx| {
        st.update_notification_with_phase(
            "Zinc 0.6.0 is ready",
            Some("Restart Zinc to finish updating.".into()),
            ToastKind::Success,
            Some(UpdateNotificationPhase::ReadyToRestart {
                version: "0.6.0".into(),
                manual_only: false,
            }),
            cx,
        );
    });
    r.draw(980.0, 720.0);
    assert_eq!(r.tray().len(), 1);
    assert!(r.cx.debug_bounds("update-notif-restart").is_some());

    // Clicking "Ignore for now" remembers the version and clears both toast and tray.
    let ignore_bounds = r
        .cx
        .debug_bounds("update-notif-ignore")
        .expect("toast Ignore for now button");
    r.cx.simulate_click(ignore_bounds.center(), Modifiers::default());
    r.draw(980.0, 720.0);
    assert_eq!(
        r.cx.read(|cx| r.state.read(cx).ignored_update_version.clone()),
        Some("0.6.0".to_owned())
    );
    assert_eq!(
        r.cx.read(|cx| r.state.read(cx).pending_update_action),
        Some(PendingUpdateNotificationAction::IgnoreForNow)
    );
    assert!(r.drawn().is_empty());
    assert!(r.tray().is_empty());

    // Also verify tray Ignore works after the toast auto-hides.
    r.state.update(r.cx, |st, cx| {
        st.update_notification_with_phase(
            "Zinc 0.7.0 is ready",
            Some("Restart Zinc to finish updating.".into()),
            ToastKind::Success,
            Some(UpdateNotificationPhase::ReadyToRestart {
                version: "0.7.0".into(),
                manual_only: false,
            }),
            cx,
        );
    });
    r.pump();
    r.tick(TOAST_UPDATE_AUTO_HIDE_SECS * 1000 + 100);
    assert!(r.drawn().is_empty());
    assert_eq!(r.tray().len(), 1);
    r.state.update(r.cx, |st, cx| st.open_notification_tray(cx));
    r.draw(980.0, 720.0);
    let tray_ignore = r
        .cx
        .debug_bounds("tray-update-notif-ignore")
        .expect("tray Ignore for now button");
    r.cx.simulate_click(tray_ignore.center(), Modifiers::default());
    r.draw(980.0, 720.0);
    assert_eq!(
        r.cx.read(|cx| r.state.read(cx).ignored_update_version.clone()),
        Some("0.7.0".to_owned())
    );
    assert!(r.tray().is_empty());
}
