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
    AppState, TOAST_AUTO_HIDE_SECS, TOAST_HISTORY_LIMIT, TOAST_PROGRESS_AUTO_HIDE_SECS, ToastKind,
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
fn info_toast_hides_itself_and_stays_in_the_tray(cx: &mut TestAppContext) {
    let mut r = open(cx, "notifications-info-timeout");
    r.toast("Saved search updated", ToastKind::Info);
    assert_eq!(r.drawn(), ["Saved search updated"]);
    assert_eq!(r.unread(), 1);

    r.tick(TOAST_AUTO_HIDE_SECS * 1000 - 200);
    assert_eq!(
        r.drawn(),
        ["Saved search updated"],
        "still on screen before its timeout"
    );

    r.tick(500);
    assert!(r.drawn().is_empty(), "the Info toast hid itself");
    assert_eq!(
        r.tray(),
        [("Saved search updated".to_owned(), ToastKind::Info)],
        "the hidden toast stays in the tray history"
    );
    assert_eq!(r.unread(), 1, "hiding does not read the notification");
}

#[gpui::test]
fn error_toast_stays_until_it_is_dismissed(cx: &mut TestAppContext) {
    let mut r = open(cx, "notifications-error-stays");
    r.toast("Could not open the PDF", ToastKind::Error);

    r.tick(3 * TOAST_AUTO_HIDE_SECS * 1000);
    assert_eq!(
        r.drawn(),
        ["Could not open the PDF"],
        "an Error toast has no timeout"
    );

    let id = r.cx.read(|cx| r.state.read(cx).toasts[0].id);
    r.state.update(r.cx, |st, cx| st.dismiss_toast(id, cx));
    assert!(r.drawn().is_empty(), "a click dismisses the toast");
    assert_eq!(r.tray().len(), 1, "the tray keeps the dismissed error");
}

#[gpui::test]
fn fifth_toast_does_not_grow_the_screen_stack_beyond_three(cx: &mut TestAppContext) {
    let mut r = open(cx, "notifications-stack-cap");
    for i in 0..5 {
        // Error toasts never time out, so the stack really holds five.
        r.toast(&format!("Toast {i}"), ToastKind::Error);
    }
    assert_eq!(r.on_screen(), 5);
    assert_eq!(
        r.drawn(),
        ["Toast 2", "Toast 3", "Toast 4"],
        "the newest three, oldest above"
    );
    assert_eq!(r.tray().len(), 5, "all five stay in the tray");

    // Render-level proof: the overlay lays out a row per drawn toast, no more.
    r.draw();
    assert!(
        r.cx.debug_bounds("overlay-toast-2").is_some(),
        "a third row was rendered"
    );
    drop(r);

    let mut one = open(cx, "notifications-stack-one");
    one.toast("Only toast", ToastKind::Error);
    one.draw();
    assert!(
        one.cx.debug_bounds("overlay-toast-0").is_some(),
        "the single row was rendered"
    );
    assert!(
        one.cx.debug_bounds("overlay-toast-1").is_none(),
        "no second row for a single toast"
    );
}

#[gpui::test]
fn tray_history_caps_at_fifty_and_is_newest_first(cx: &mut TestAppContext) {
    let mut r = open(cx, "notifications-tray-cap");
    for i in 0..TOAST_HISTORY_LIMIT + 5 {
        r.toast(&format!("Toast {i}"), ToastKind::Info);
    }

    let tray = r.tray();
    assert_eq!(tray.len(), TOAST_HISTORY_LIMIT, "the tray keeps fifty");
    assert_eq!(tray[0].0, "Toast 54", "the newest notification is first");
    assert_eq!(
        tray[TOAST_HISTORY_LIMIT - 1].0,
        "Toast 5",
        "the oldest five dropped off"
    );
}

#[gpui::test]
fn unread_count_increments_and_opening_the_tray_clears_it(cx: &mut TestAppContext) {
    let mut r = open(cx, "notifications-unread");
    for i in 0..3 {
        r.toast(&format!("Toast {i}"), ToastKind::Info);
    }
    assert_eq!(r.unread(), 3);

    r.state.update(r.cx, |st, cx| st.open_notification_tray(cx));
    assert!(r.cx.read(|cx| r.state.read(cx).notification_tray_open));
    assert_eq!(r.unread(), 0, "opening the tray reads every notification");

    r.state
        .update(r.cx, |st, cx| st.close_notification_tray(cx));
    assert_eq!(r.unread(), 0);

    // A toast that arrives while the tray is open is already on screen in the tray.
    r.state.update(r.cx, |st, cx| st.open_notification_tray(cx));
    r.toast("Toast while open", ToastKind::Info);
    assert_eq!(r.unread(), 0);

    r.state
        .update(r.cx, |st, cx| st.toggle_notification_tray(cx));
    assert!(!r.cx.read(|cx| r.state.read(cx).notification_tray_open));
}

#[gpui::test]
fn clear_all_empties_the_tray(cx: &mut TestAppContext) {
    let mut r = open(cx, "notifications-clear-all");
    r.toast("First", ToastKind::Info);
    r.toast("Second", ToastKind::Error);
    assert_eq!(r.unread(), 2);

    r.state.update(r.cx, |st, cx| st.clear_notifications(cx));
    assert!(r.tray().is_empty(), "Clear all empties the history");
    assert!(r.drawn().is_empty(), "Clear all hides the toasts on screen");
    assert_eq!(r.unread(), 0);
}

#[gpui::test]
fn upsert_updates_one_entry_and_restarts_its_timer(cx: &mut TestAppContext) {
    let mut r = open(cx, "notifications-upsert");
    let id = r.state.update(r.cx, |st, cx| {
        st.upsert_toast(
            None,
            "Retrieving metadata",
            Some("0 of 3".to_owned()),
            ToastKind::Info,
            cx,
        )
    });
    r.pump();
    assert_eq!(r.tray().len(), 1);
    assert_eq!(r.unread(), 1);

    r.tick(TOAST_PROGRESS_AUTO_HIDE_SECS * 1000 - 1000);
    r.state.update(r.cx, |st, cx| {
        st.upsert_toast(
            Some(id),
            "Retrieving metadata",
            Some("2 of 3".to_owned()),
            ToastKind::Info,
            cx,
        );
    });
    r.pump();

    let (tray, description) = r.cx.read(|cx| {
        let st = r.state.read(cx);
        (
            st.notifications
                .iter()
                .map(|n| n.title.clone())
                .collect::<Vec<_>>(),
            st.notifications[0].description.clone(),
        )
    });
    assert_eq!(tray, ["Retrieving metadata"], "an update adds no entry");
    assert_eq!(
        description.as_deref(),
        Some("2 of 3"),
        "the row follows the toast"
    );
    assert_eq!(r.unread(), 1, "an update does not count again");
    assert_eq!(r.drawn(), ["Retrieving metadata"]);

    // The first timer was due at 10 s; the update restarted it.
    r.tick(2000);
    assert_eq!(r.drawn().len(), 1, "the update restarted the timer");

    r.tick(TOAST_PROGRESS_AUTO_HIDE_SECS * 1000);
    assert!(
        r.drawn().is_empty(),
        "hidden once the restarted timer expires"
    );
    assert_eq!(r.tray().len(), 1, "the tray keeps the finished progress");
}
